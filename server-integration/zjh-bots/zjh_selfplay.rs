//! 炸金花 bot measurement rig: one learning exploiter (or a scripted player)
//! against the table bots, on the real `server::zjh::hand::Hand` engine.
//!
//! The exploiter is a tabular Monte-Carlo learner over a coarse view of its own
//! public situation (blind or its hand-strength bucket, round, price, live
//! opponents and what they showed). It learns whatever line wins the most
//! antes a hand against the bots as they are, including their online reads
//! (`server::bot_adapt`), which see it as one human account. Its final
//! greedy result is a lower bound on how exploitable the bots are; the lines
//! it settles on are printed so a leak can be read off and fixed in
//! `server/src/zjh/bot.rs`.
//!
//! No server session, WebSocket or database. Run it optimised (millions of
//! hands):
//!
//! ```text
//! env -u DATABASE_URL CARGO_PROFILE_DEV_OPT_LEVEL=2 cargo run -p server \
//!   --example zjh_selfplay -- --seats 6 --rounds 3 --train 2000000 --eval 300000
//! ```
//!
//! `--player` picks the non-bot seat: `learner` (default), `blind-raise:<antes>`
//! (raise blind to that level at once, look when a bot stays, go on with a
//! pair or better), `station` (looks, then calls any pair or ace high down),
//! `pair-or-fold`, or `population` (keeps and raises looked hands at the rates
//! measured from real play).

use std::collections::HashMap;

use rand::{rngs::StdRng, seq::SliceRandom, Rng, SeedableRng};
use server::zjh::{
    bot,
    hand::{Action, Hand, HandConfig, Legal, LogEntry},
    rules::{self, Card, Category, HandValue},
};

const HERO: usize = 0;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Move {
    Fold,
    Look,
    Call,
    /// Raise to this many antes.
    Raise(u64),
    /// Compare with an opponent that has not raised after looking.
    CompareSoft,
    /// Compare with the latest raiser.
    CompareHard,
    AllIn,
}

const RAISE_TO: [u64; 6] = [2, 5, 10, 20, 35, 50];

/// Strength order of every three-card hand, for percentile buckets.
struct Strength {
    sorted: Vec<(u8, [u8; 3])>,
}

fn key(v: &HandValue) -> (u8, [u8; 3]) {
    let c = match v.category {
        Category::HighCard => 0,
        Category::Pair => 1,
        Category::Straight => 2,
        Category::Flush => 3,
        Category::StraightFlush => 4,
        Category::Leopard => 5,
    };
    (c, v.keys)
}

impl Strength {
    fn new(wild: rules::Wild) -> Self {
        let deck = rules::room_deck(wild);
        let mut sorted = Vec::new();
        for a in 0..deck.len() {
            for b in a + 1..deck.len() {
                for c in b + 1..deck.len() {
                    sorted.push(key(&rules::evaluate_with(
                        &[deck[a], deck[b], deck[c]],
                        wild,
                    )));
                }
            }
        }
        sorted.sort_unstable();
        Self { sorted }
    }

    fn percentile(&self, v: &HandValue) -> f64 {
        let k = key(v);
        self.sorted.partition_point(|x| *x < k) as f64 / self.sorted.len() as f64
    }

    fn bucket(&self, v: &HandValue) -> u32 {
        const EDGES: [f64; 8] = [0.4, 0.6, 0.74, 0.83, 0.91, 0.955, 0.99, 2.0];
        let p = self.percentile(v);
        EDGES.iter().position(|e| p < *e).unwrap() as u32 + 1
    }
}

struct Seen {
    live: usize,
    looked: usize,
    looked_raiser: bool,
    last_raiser: Option<usize>,
    hero_raised: bool,
}

fn seen(hand: &Hand) -> Seen {
    let mut looked = Vec::new();
    let mut looked_raiser = false;
    let mut last_raiser = None;
    let mut hero_raised = false;
    for e in &hand.log {
        match e {
            LogEntry::Look { seat } => looked.push(*seat),
            LogEntry::Raise { seat, .. } if *seat == HERO => hero_raised = true,
            LogEntry::Raise { seat, .. } => {
                last_raiser = Some(*seat);
                if looked.contains(seat) {
                    looked_raiser = true;
                }
            }
            _ => {}
        }
    }
    let opp = || hand.players.iter().filter(|p| p.active() && p.seat != HERO);
    let last_raiser = last_raiser.filter(|s| opp().any(|p| p.seat == *s));
    Seen {
        live: opp().count(),
        looked: opp().filter(|p| p.looked).count(),
        looked_raiser: looked_raiser && opp().any(|p| p.looked),
        last_raiser,
        hero_raised,
    }
}

fn info(hand: &Hand, strength: &Strength) -> u32 {
    let me = hand.participant(HERO).unwrap();
    let s = seen(hand);
    let own = if me.looked {
        strength.bucket(&me.value)
    } else {
        0
    };
    let round = if hand.round <= 1 {
        0
    } else if hand.round >= hand.cfg.max_rounds {
        2
    } else {
        1
    };
    let level = match hand.level / hand.cfg.ante {
        0..=1 => 0,
        2..=3 => 1,
        4..=10 => 2,
        11..=25 => 3,
        _ => 4,
    };
    let live = s.live.min(3) as u32 - 1;
    let looked = if s.looked == 0 {
        0
    } else if s.looked == s.live {
        2
    } else {
        1
    };
    let mut k = own;
    k = k * 3 + round;
    k = k * 5 + level;
    k = k * 3 + live;
    k = k * 3 + looked;
    k = k * 2 + u32::from(s.looked_raiser);
    k * 2 + u32::from(s.hero_raised)
}

fn describe(k: u32) -> String {
    let mut k = k;
    let hero_raised = k % 2;
    k /= 2;
    let looked_raiser = k % 2;
    k /= 2;
    let looked = k % 3;
    k /= 3;
    let live = k % 3 + 1;
    k /= 3;
    let level = ["1", "2-3", "4-10", "11-25", "26+"][(k % 5) as usize];
    k /= 5;
    let round = ["first", "mid", "last"][(k % 3) as usize];
    k /= 3;
    let own = if k == 0 {
        "blind".to_string()
    } else {
        format!("b{k}")
    };
    format!(
        "{own:5} round={round:5} level={level:5} opp={live}{} looked={} lraiser={looked_raiser} iraised={hero_raised}",
        if live == 3 { "+" } else { " " },
        ["none", "some", "all"][looked as usize]
    )
}

fn moves(hand: &Hand, legal: &Legal) -> Vec<Move> {
    let mut out = vec![Move::Fold];
    let me = hand.participant(HERO).unwrap();
    if !me.looked {
        out.push(Move::Look);
    }
    if legal.call_cost.is_some() {
        out.push(Move::Call);
    } else if legal.all_in_cost.is_some() {
        out.push(Move::AllIn);
    }
    for to in RAISE_TO {
        if legal.raises.iter().any(|r| r.level == to * hand.cfg.ante) {
            out.push(Move::Raise(to));
        }
    }
    if !legal.compare_targets.is_empty() {
        let s = seen(hand);
        out.push(Move::CompareSoft);
        if s.last_raiser.is_some() {
            out.push(Move::CompareHard);
        }
    }
    out
}

fn to_action(hand: &Hand, legal: &Legal, m: Move) -> Action {
    match m {
        Move::Fold => Action::Fold,
        Move::Look => Action::Look,
        Move::Call => Action::Call,
        Move::AllIn => Action::AllIn,
        Move::Raise(to) => Action::Raise {
            level: to * hand.cfg.ante,
        },
        Move::CompareSoft | Move::CompareHard => {
            let s = seen(hand);
            let target = if m == Move::CompareHard {
                s.last_raiser
            } else {
                legal
                    .compare_targets
                    .iter()
                    .copied()
                    .filter(|t| Some(*t) != s.last_raiser)
                    .min_by_key(|t| hand.participant(*t).is_some_and(|p| p.looked))
            };
            Action::Compare {
                target: target.unwrap_or(legal.compare_targets[0]),
            }
        }
    }
}

#[derive(Default)]
struct Learner {
    q: HashMap<(u32, Move), (f64, f64)>,
    visits: HashMap<u32, u64>,
}

impl Learner {
    fn pick(&mut self, k: u32, options: &[Move], eps: f64, rng: &mut StdRng) -> Move {
        *self.visits.entry(k).or_default() += 1;
        if rng.gen_bool(eps) {
            return *options.choose(rng).unwrap();
        }
        // Untried moves first, then the best mean.
        let mut best = options[0];
        let mut best_v = f64::NEG_INFINITY;
        for &m in options {
            let v = match self.q.get(&(k, m)) {
                Some((sum, n)) if *n >= 30.0 => sum / n,
                _ => return m,
            };
            if v > best_v {
                best_v = v;
                best = m;
            }
        }
        best
    }

    /// Q-learning along the hand, last decision first: a move is worth the
    /// best move known at the next decision (the hand's result at the last
    /// one), so one explored blunder later in a hand does not condemn the
    /// moves before it. Recent results count more, since the bots adapt.
    fn learn(&mut self, path: &[(u32, Move)], options: &[Vec<Move>], reward: f64) {
        let mut target = reward;
        for (i, step) in path.iter().enumerate().rev() {
            let e = self.q.entry(*step).or_default();
            e.0 = e.0 * 0.999 + target;
            e.1 = e.1 * 0.999 + 1.0;
            let best = options[i]
                .iter()
                .filter_map(|m| self.q.get(&(step.0, *m)))
                .filter(|(_, n)| *n >= 30.0)
                .map(|(sum, n)| sum / n)
                .fold(f64::NEG_INFINITY, f64::max);
            // Until a state is explored, pass the sampled result through.
            if best.is_finite() {
                target = best;
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Player {
    Learner,
    BlindRaise(u64),
    Station,
    PairOrFold,
    Population,
}

/// Share of looked hands real players kept at their next decision, by
/// strength decile (weakest first), measured over 57 000 natural-deck hands
/// from the hosted tables. It barely moves with the price, so one row serves
/// every level.
const KEPT: [f64; 10] = [0.08, 0.08, 0.11, 0.16, 0.23, 0.36, 0.57, 0.76, 0.92, 0.99];

/// A stand-in for the measured player population: looks about half the time
/// each turn, keeps a looked hand by [`KEPT`], raises a third of the hands
/// it keeps (any size, as measured: size did not follow strength) and
/// compares from round two now and then.
fn population(hand: &Hand, legal: &Legal, strength: &Strength, rng: &mut StdRng) -> Action {
    let me = hand.participant(HERO).unwrap();
    let call = if legal.call_cost.is_some() {
        Action::Call
    } else {
        Action::AllIn
    };
    let raise = |rng: &mut StdRng| {
        let to = *RAISE_TO.choose(rng).unwrap() * hand.cfg.ante;
        legal
            .raises
            .iter()
            .find(|r| r.level >= to)
            .map(|r| Action::Raise { level: r.level })
    };
    if !me.looked {
        if rng.gen_bool(0.5) {
            return Action::Look;
        }
        if rng.gen_bool(0.12) {
            if let Some(r) = raise(rng) {
                return r;
            }
        }
        return call;
    }
    let pct = strength.percentile(&me.value);
    if !rng.gen_bool(KEPT[((pct * 10.0) as usize).min(9)]) {
        return Action::Fold;
    }
    if legal.call_cost.is_some() && rng.gen_bool(0.3) {
        if let Some(r) = raise(rng) {
            return r;
        }
    }
    if !legal.compare_targets.is_empty() && rng.gen_bool(0.3) {
        return to_action(hand, legal, Move::CompareSoft);
    }
    call
}

fn scripted(player: Player, hand: &Hand, legal: &Legal, strength: &Strength) -> Action {
    let me = hand.participant(HERO).unwrap();
    let s = seen(hand);
    let pct = strength.percentile(&me.value);
    let pair = pct >= 0.744;
    let call = if legal.call_cost.is_some() {
        Action::Call
    } else {
        Action::AllIn
    };
    match player {
        Player::Learner | Player::Population => unreachable!(),
        Player::BlindRaise(to) => {
            if !me.looked {
                if !s.hero_raised {
                    if legal.raises.iter().any(|r| r.level == to * hand.cfg.ante) {
                        return Action::Raise {
                            level: to * hand.cfg.ante,
                        };
                    }
                    return call;
                }
                return Action::Look;
            }
            if !pair {
                return Action::Fold;
            }
            if hand.round >= 2 && !legal.compare_targets.is_empty() && pct < 0.93 {
                return to_action(hand, legal, Move::CompareSoft);
            }
            call
        }
        Player::Station => {
            if !me.looked {
                return Action::Look;
            }
            if pct >= 0.58 {
                call
            } else {
                Action::Fold
            }
        }
        Player::PairOrFold => {
            if !me.looked {
                return Action::Look;
            }
            if pair {
                call
            } else {
                Action::Fold
            }
        }
    }
}

struct Args {
    seats: usize,
    rounds: u8,
    train: u64,
    eval: u64,
    stack: u64,
    look_mult: u64,
    compare_mult: u64,
    cap: u64,
    seed: u64,
    player: Player,
    top: usize,
}

fn args() -> Args {
    let mut a = Args {
        seats: 6,
        rounds: 3,
        train: 1_000_000,
        eval: 200_000,
        stack: 200,
        look_mult: 2,
        compare_mult: 2,
        cap: 100,
        seed: 1,
        player: Player::Learner,
        top: 40,
    };
    let v: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i + 1 < v.len() {
        let val = &v[i + 1];
        match v[i].as_str() {
            "--seats" => a.seats = val.parse().unwrap(),
            "--rounds" => a.rounds = val.parse().unwrap(),
            "--train" => a.train = val.parse().unwrap(),
            "--eval" => a.eval = val.parse().unwrap(),
            "--stack" => a.stack = val.parse().unwrap(),
            "--look-mult" => a.look_mult = val.parse().unwrap(),
            "--compare-mult" => a.compare_mult = val.parse().unwrap(),
            "--cap" => a.cap = val.parse().unwrap(),
            "--seed" => a.seed = val.parse().unwrap(),
            "--top" => a.top = val.parse().unwrap(),
            "--player" => {
                a.player = match val.as_str() {
                    "learner" => Player::Learner,
                    "station" => Player::Station,
                    "pair-or-fold" => Player::PairOrFold,
                    "population" => Player::Population,
                    other => Player::BlindRaise(
                        other
                            .strip_prefix("blind-raise:")
                            .and_then(|n| n.parse().ok())
                            .expect("unknown --player"),
                    ),
                }
            }
            other => panic!("unknown argument {other}"),
        }
        i += 2;
    }
    a
}

fn main() {
    let a = args();
    let ante = 10u64;
    let cfg = HandConfig {
        ante,
        max_rounds: a.rounds,
        bonus: Default::default(),
        wild_rank: None,
        jokers: false,
        wild_bonus: false,
        compare_mult: a.compare_mult,
        look_mult: a.look_mult,
        bet_cap_antes: a.cap,
        five_pick: false,
    };
    bot::prepare(cfg.wild(), false);
    let strength = Strength::new(cfg.wild());
    let mut rng = StdRng::seed_from_u64(a.seed);
    let user = uuid::Uuid::from_u128(rng.gen());
    let humans = [(HERO, user)];
    let room_code = format!("{:04}", rng.gen_range(0..10000));
    let seats: Vec<(usize, u64)> = (0..a.seats).map(|s| (s, a.stack * ante)).collect();
    let mut deck: Vec<Card> = rules::room_deck(cfg.wild());
    let mut learner = Learner::default();
    let total = a.train + a.eval;
    let (mut chunk_net, mut chunk_n) = (0.0, 0u64);
    let (mut eval_net, mut eval_sq) = (0.0, 0.0);
    let mut lines: HashMap<(u32, Move), u64> = HashMap::new();
    let mut ends: HashMap<&'static str, (u64, f64)> = HashMap::new();
    for n in 0..total {
        let training = n < a.train;
        let eps = if training {
            0.02 + 0.28 * (1.0 - n as f64 / a.train as f64).powi(2)
        } else {
            0.0
        };
        deck.shuffle(&mut rng);
        let dealer = (n as usize) % a.seats;
        let mut hand = Hand::new(cfg, &seats, dealer, &deck).expect("deal");
        let hand_id = uuid::Uuid::from_u128(rng.gen());
        let context = bot::Context {
            room_code: &room_code,
            hand_id,
            humans: &humans,
            beans: true,
        };
        let mut path: Vec<(u32, Move)> = Vec::new();
        let mut offered: Vec<Vec<Move>> = Vec::new();
        let mut guard = 0;
        while let Some(seat) = hand.to_act_seat() {
            guard += 1;
            assert!(guard < 2000, "hand does not end");
            let action = if seat == HERO {
                let legal = hand.legal(HERO);
                match a.player {
                    Player::Learner => {
                        let k = info(&hand, &strength);
                        let options = moves(&hand, &legal);
                        let m = learner.pick(k, &options, eps, &mut rng);
                        path.push((k, m));
                        offered.push(options);
                        to_action(&hand, &legal, m)
                    }
                    Player::Population => population(&hand, &legal, &strength, &mut rng),
                    p => scripted(p, &hand, &legal, &strength),
                }
            } else {
                bot::decide(&hand, seat, &context, &mut rng).action
            };
            if hand.apply(seat, action).is_err() {
                // Never expected; a refused action folds like a timeout.
                eprintln!("refused {action:?} by seat {seat}");
                hand.apply(seat, Action::Fold).expect("fold");
            }
        }
        let outcome = hand.outcome.as_ref().expect("finished");
        let net = outcome
            .deltas
            .iter()
            .find(|(s, _)| *s == HERO)
            .map_or(0.0, |(_, d)| *d as f64 / ante as f64);
        bot::observe_settled(&hand, humans.iter().copied(), true);
        if matches!(a.player, Player::Learner) {
            learner.learn(&path, &offered, net);
        }
        if !training {
            eval_net += net;
            eval_sq += net * net;
            for step in &path {
                *lines.entry(*step).or_default() += 1;
            }
            let hero = hand.participant(HERO).unwrap();
            let end = if hero.folded && !hero.lost_compare {
                "hero folded"
            } else if outcome.showdown || hero.lost_compare {
                "showdown/compare"
            } else {
                "all bots out"
            };
            let e = ends.entry(end).or_default();
            e.0 += 1;
            e.1 += net;
        }
        chunk_net += net;
        chunk_n += 1;
        if chunk_n == (total / 20).max(1) {
            eprintln!(
                "hands {:>9} {} eps {:.3}  hero {:+.3} antes/hand",
                n + 1,
                if training { "train" } else { "eval " },
                eps,
                chunk_net / chunk_n as f64
            );
            chunk_net = 0.0;
            chunk_n = 0;
        }
    }
    let n = a.eval.max(1) as f64;
    let mean = eval_net / n;
    let se = ((eval_sq / n - mean * mean) / n).sqrt();
    println!(
        "RESULT seats={} rounds={} look_mult={} compare_mult={} cap={} stack={}: hero {:+.3} ± {:.3} antes/hand over {} hands",
        a.seats, a.rounds, a.look_mult, a.compare_mult, a.cap, a.stack, mean, 2.0 * se, a.eval
    );
    let mut ends: Vec<_> = ends.into_iter().collect();
    ends.sort_by_key(|e| std::cmp::Reverse(e.1 .0));
    for (end, (count, net)) in ends {
        println!(
            "  {end:18} {:5.1}%  {:+.2} antes each",
            100.0 * count as f64 / n,
            net / count as f64
        );
    }
    let mut lines: Vec<_> = lines.into_iter().collect();
    lines.sort_by_key(|l| std::cmp::Reverse(l.1));
    for ((k, m), count) in lines.into_iter().take(a.top) {
        let value = learner.q.get(&(k, m)).map_or(0.0, |(s, n)| s / n);
        println!(
            "  {:6.2}%  {}  -> {:?}  ({:+.2})",
            100.0 * count as f64 / n,
            describe(k),
            m,
            value
        );
    }
}
