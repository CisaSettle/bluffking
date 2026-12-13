//! A reusable initial river strategy distilled from exact-combo self-play.
//! Nothing in training or validation comes from a live player's private cards.

use super::{
    ranked_rows,
    solve::{self, Combo, Policy, Training},
};
use engine::solver::preflop_charts::{hand_key, lookup, ActionBucket, PositionBucket};
use engine::{BoardCards, Deck, PokerRng};
use rand::{rngs::StdRng, RngCore, SeedableRng};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const BINS: usize = 12;
const SCALE: u16 = 10_000;
const GAP: f64 = 0.0025;
const TRAIN_ROOTS: usize = 6;
const HOLDOUT_ROOTS: usize = 8;

/// Fixed-point probabilities at the four river decision nodes, ordered from
/// weak to strong. Persisted as part of the versioned daily champion.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Prior {
    frequencies: [[u16; 4]; BINS],
}

impl Default for Prior {
    fn default() -> Self {
        Self {
            // Distilled on the reserved bootstrap stream and independently
            // admitted. The calibration test regenerates these exact integers.
            frequencies: [
                [4817, 7177, 2501, 2501],
                [6354, 6255, 2501, 2501],
                [3770, 3700, 2696, 2857],
                [4575, 3444, 4582, 3705],
                [3077, 2722, 4856, 4273],
                [6344, 6188, 5081, 7028],
                [3516, 4618, 6569, 6410],
                [5198, 5574, 6861, 6486],
                [5831, 6798, 7499, 7423],
                [6978, 7498, 7497, 7499],
                [5039, 7498, 7499, 7499],
                [5613, 7498, 7499, 7499],
            ],
        }
    }
}

fn bins(rows: &[Combo]) -> Vec<usize> {
    let mut out = Vec::with_capacity(rows.len());
    for tied in rows.chunk_by(|a, b| a.rank == b.rank) {
        // Every tied hand has the same midrank in the board's complete set
        // of legal pockets. No opponent holding or query hand enters here.
        let bin = ((2 * out.len() + tied.len()) * BINS) / (2 * rows.len());
        out.resize(out.len() + tied.len(), bin);
    }
    out
}

impl Prior {
    const NEUTRAL: Self = Self {
        frequencies: [[SCALE / 2; 4]; BINS],
    };

    pub(in crate::bot) fn valid(&self) -> bool {
        self.frequencies.iter().flatten().all(|&v| v <= SCALE)
    }

    pub(super) fn actions(&self, rows: &[Combo]) -> Vec<[f64; 4]> {
        bins(rows)
            .into_iter()
            .map(|bin| self.frequencies[bin].map(|v| f64::from(v) / f64::from(SCALE)))
            .collect()
    }

    /// Train from this prior for exactly the original solve's iteration count.
    /// The worker can discard this optional branch at any budget boundary.
    fn challenger(
        &self,
        rows: &[Combo],
        pot: u32,
        bet: u32,
        base: &Policy,
        mut within_budget: impl FnMut() -> bool,
    ) -> Option<Policy> {
        if self == &Self::NEUTRAL || base.iterations > 64 || !within_budget() {
            return None;
        }
        let learned = solve::solve(
            rows,
            pot,
            bet,
            base.iterations,
            GAP,
            Training::Fixed(self),
            &mut within_budget,
        )?;
        (solve::improves(learned.gaps, base.gaps) && within_budget()).then_some(learned)
    }

    pub(super) fn challenge(
        &self,
        rows: &[Combo],
        pot: u32,
        bet: u32,
        base: Policy,
        within_budget: impl FnMut() -> bool,
    ) -> Policy {
        self.challenger(rows, pot, bet, &base, within_budget)
            .unwrap_or(base)
    }
}

struct Root {
    rows: Vec<Combo>,
    pot: u32,
}

impl Root {
    /// Reference roots use independently shuffled standard boards. Alternate
    /// a uniform prior with the engine's published BB-vs-open and BTN-open
    /// ranges to cover both symmetric and asymmetric ranges. Real river
    /// queries use their own full preflop and postflop reaches.
    fn sample(rng: &mut StdRng, index: usize, used: &mut BTreeSet<u64>) -> Option<Self> {
        let board = (0..8).find_map(|_| {
            let mut seed = [0; 32];
            rng.fill_bytes(&mut seed);
            let deck = Deck::new(&mut PokerRng::from_seed_bytes(seed));
            let c = deck.cards();
            let board = BoardCards {
                flop: Some([c[0], c[1], c[2]]),
                turn: Some(c[3]),
                river: Some(c[4]),
            };
            used.insert(super::known_mask(&board)).then_some(board)
        })?;
        let rows = ranked_rows(&board, |hole| {
            if index.is_multiple_of(2) {
                return Some([1.; 2]);
            }
            let key = hand_key(hole);
            Some(
                [
                    (PositionBucket::BB, ActionBucket::FacingOpen),
                    (PositionBucket::BTN, ActionBucket::Rfi),
                ]
                .map(|(p, a)| lookup(p, a, &key).map_or(0., |c| f64::from(c.frequency))),
            )
        })?;
        Some(Self {
            rows,
            pot: 100 + (index % 2) as u32,
        })
    }

    fn bet(&self) -> u32 {
        self.pot.div_ceil(2)
    }

    fn baseline(&self) -> Option<Policy> {
        solve::solve(
            &self.rows,
            self.pot,
            self.bet(),
            256,
            GAP,
            Training::RefineOnce,
            || true,
        )
    }

    fn deployed_gaps(&self, prior: &Prior, base: &Policy) -> [f64; 2] {
        prior
            .challenger(&self.rows, self.pot, self.bet(), base, || true)
            .map_or(base.gaps, |challenger| challenger.gaps)
    }
}

#[derive(Debug, Serialize)]
pub(in crate::bot) struct Audit {
    train_roots: usize,
    holdout_roots: usize,
    promoted: bool,
    improved_roots: usize,
    regressed_roots: usize,
    before_mean_gap: [f64; 2],
    after_mean_gap: [f64; 2],
}

/// Fit one candidate on a separate stream of synthetic public roots and gate
/// it once on the day's withheld boards. No held-out strategy enters the fit.
pub(in crate::bot) fn train_day(incumbent: Prior, day: u32) -> Option<(Prior, Audit)> {
    // Daily streams are disjoint from the offline seed's fitting and holdout.
    train(incumbent, (1u64 << 32) | u64::from(day))
}

fn train(incumbent: Prior, generation: u64) -> Option<(Prior, Audit)> {
    // The day and split are packed separately; training seeds and evaluation
    // seeds differ across splits and days. Enforce disjoint boards per run.
    let mut training = StdRng::seed_from_u64(generation << 1);
    let mut holdout = StdRng::seed_from_u64((generation << 1) | 1);
    let mut used = BTreeSet::new();
    let mut sums = [[0.; 4]; BINS];
    let mut masses = [[0.; 4]; BINS];
    for index in 0..TRAIN_ROOTS {
        let root = Root::sample(&mut training, index, &mut used)?;
        let teacher = solve::solve(
            &root.rows,
            root.pot,
            root.bet(),
            96,
            GAP,
            Training::Fixed(&incumbent),
            || true,
        )?;
        for ((row, bin), strategy) in root.rows.iter().zip(bins(&root.rows)).zip(teacher.actions) {
            for node in 0..4 {
                let reach = if node == solve::OOP_CALL {
                    1. - strategy[solve::OOP_OPEN]
                } else {
                    1.
                };
                let mass = row.weight[node % 2] * reach;
                sums[bin][node] += mass * strategy[node];
                masses[bin][node] += mass;
            }
        }
    }
    let mut candidate = incumbent;
    for (bin, probabilities) in candidate.frequencies.iter_mut().enumerate() {
        for (node, prior) in probabilities.iter_mut().enumerate() {
            if masses[bin][node] > 0. {
                let teacher = f64::from(SCALE) * sums[bin][node] / masses[bin][node];
                // Retain half the previous champion's evidence across days.
                *prior = ((f64::from(*prior) + teacher) * 0.5)
                    .round()
                    .clamp(0., f64::from(SCALE)) as u16;
            }
        }
    }
    let mut audit = Audit {
        train_roots: TRAIN_ROOTS,
        holdout_roots: HOLDOUT_ROOTS,
        promoted: false,
        improved_roots: 0,
        regressed_roots: 0,
        before_mean_gap: [0.; 2],
        after_mean_gap: [0.; 2],
    };
    for index in 0..HOLDOUT_ROOTS {
        let root = Root::sample(&mut holdout, index, &mut used)?;
        let base = root.baseline()?;
        let old = root.deployed_gaps(&incumbent, &base);
        let new = root.deployed_gaps(&candidate, &base);
        audit.improved_roots += usize::from(solve::improves(new, old));
        audit.regressed_roots += usize::from(new.iter().zip(old).any(|(&a, b)| a > b));
        for seat in 0..2 {
            audit.before_mean_gap[seat] += old[seat] / HOLDOUT_ROOTS as f64;
            audit.after_mean_gap[seat] += new[seat] / HOLDOUT_ROOTS as f64;
        }
    }
    audit.promoted =
        audit.regressed_roots == 0 && solve::improves(audit.after_mean_gap, audit.before_mean_gap);
    Some((if audit.promoted { candidate } else { incumbent }, audit))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::river_model::tests::{game_at_flop, input, play};
    use engine::{PlayerAction, Street};
    use std::time::{Duration, Instant};

    /// Deterministic, DB-free replay of successive decisions from an already
    /// trained champion; the on-disk bootstrap is the first incumbent.
    #[test]
    #[ignore = "offline replay through the first successor, up to 30 self-training days"]
    fn replay_daily_shark_champion_succession() {
        let mut champion = Prior::default();
        let mut promotions = 0;
        for day in 739_952..739_982 {
            let (selected, audit) = train_day(champion, day).unwrap();
            assert_eq!(selected != champion, audit.promoted);
            if audit.promoted {
                assert_eq!(audit.regressed_roots, 0);
                promotions += 1;
            }
            eprintln!("generation={day} {audit:?}");
            champion = selected;
            if promotions > 0 {
                break;
            }
        }
        assert_eq!(promotions, 1);
        assert_ne!(champion, Prior::default());
    }

    #[test]
    fn daily_champion_reloads_and_changes_only_certified_fresh_roots() {
        let neutral = Prior::NEUTRAL;
        let (learned, audit) = train(neutral, 739_952).unwrap();
        eprintln!("seed held-out evaluation {audit:?}");
        assert_eq!(learned, Prior::default());
        assert!(audit.promoted && learned != neutral);
        let saved = serde_json::to_vec(&learned).unwrap();
        let restored: Prior = serde_json::from_slice(&saved).unwrap();
        assert!(restored.valid());
        let (next, daily_audit) = train_day(restored, 739_952).unwrap();
        eprintln!("daily evaluation {daily_audit:?}");
        assert_eq!(next != restored, daily_audit.promoted);
        assert_eq!(
            daily_audit.promoted,
            daily_audit.regressed_roots == 0
                && solve::improves(daily_audit.after_mean_gap, daily_audit.before_mean_gap)
        );
        let mut invalid = restored;
        invalid.frequencies[0][0] = SCALE + 1;
        assert!(!invalid.valid());
        let mut changed = 0;
        for seed in [7, 23, 37, 47, 71, 89] {
            let mut hand = game_at_flop(seed);
            while hand.snapshot().street != Street::River {
                play(&mut hand, PlayerAction::Check);
            }
            let (request, _) = input(&hand).unwrap();
            let base = request
                .clone()
                .solve_with_prior(Instant::now() + Duration::from_secs(3), &neutral)
                .unwrap();
            let solved = request
                .clone()
                .solve_with_prior(Instant::now() + Duration::from_secs(3), &restored)
                .unwrap();
            assert_eq!(base.policy.iterations, solved.policy.iterations);
            if solved.policy.actions != base.policy.actions {
                assert!(solve::improves(solved.policy.gaps, base.policy.gaps));
                let normal = request
                    .solve(Instant::now() + Duration::from_millis(400))
                    .unwrap();
                assert_eq!(normal.policy.actions, solved.policy.actions);
                // Expiry after the audit but before handing off its result.
                let mut checks = 0;
                assert!(restored
                    .challenger(
                        &base.rows,
                        base.root.pot,
                        base.root.bet,
                        &base.policy,
                        || {
                            checks += 1;
                            true
                        }
                    )
                    .is_some());
                let mut remaining = checks;
                assert!(restored
                    .challenger(
                        &base.rows,
                        base.root.pot,
                        base.root.bet,
                        &base.policy,
                        || {
                            remaining -= 1;
                            remaining > 0
                        }
                    )
                    .is_none());
                changed += 1;
            } else {
                assert_eq!(solved.policy.gaps, base.policy.gaps);
            }
            eprintln!(
                "fresh root {seed} {:?} -> {:?}",
                base.policy.gaps, solved.policy.gaps
            );
            let before = base.policy.gaps;
            let retained = restored.challenge(
                &base.rows,
                base.root.pot,
                base.root.bet,
                base.policy,
                || false,
            );
            assert_eq!(retained.gaps, before);
        }
        assert!(changed > 0);
    }
}
