//! One 炸金花 hand as a pure state machine (no IO, no clocks, no RNG).
//!
//! Betting unit: a blind (闷牌) player pays the current level, a player who
//! has looked pays the room's look multiplier times the level. Raising lifts the
//! level in ante increments. Each payment is capped at the room's bet limit,
//! and the level itself stops at that limit divided by the look multiplier
//! ([`HandConfig::level_cap`]): with a 50-ante limit and 2× looked price a
//! blind bet tops out at 25 antes, so the looked call is the full 50. A blind
//! player's 比牌 payment stops at the same 25 and a looked one's at 50
//! ([`HandConfig::payment_cap`]), so looking always costs the multiple.
//! Compare (比牌) is allowed from round 2 and costs
//! `compare_mult` call units (room setting, default two), and a tie loses for the
//! initiator. After `max_rounds` full rounds all remaining players are forced to
//! show down. An optional 赖子 rank makes every card of that rank wild, and
//! an optional 大小王 setting adds two wild jokers to the deck
//! ([`rules::evaluate_with`]); a hand made with a 赖子 collects the 喜钱 bonus
//! only when the room enables `wild_bonus`.
//!
//! 五选三 (room setting): each seat is dealt five cards and keeps three. A
//! player picks after looking, before any further bet, and the two discards
//! are then public. A seat that has not picked plays the best three of its
//! five: a compare or the end of the hand fixes that choice, and a blind
//! seat's discards stay hidden until it looks or its cards are shown.
//!
//! Admission funds the ante and one looked minimum call. Later actions are
//! limited by the remaining stack. An exhausting raise opens one final
//! response per live opponent, even at the round limit. Only those payments
//! and the raise are layered by blind-equivalent price. Earlier money stays
//! in the main pot. Outside this response cycle an exhausting call still
//! ends betting immediately and covers bets since the caller's last turn.

use std::collections::HashSet;

use serde::Serialize;

use super::rules::{self, Card, Category, HandValue};

/// Conservative bot sizing preferences, not the legal raise limit.
pub const RAISE_MULTS: [u64; 4] = [2, 3, 5, 10];
pub const DEFAULT_LOOK_MULT: u64 = 2;
pub const MAX_LOOK_MULT: u64 = 3;
pub const DEFAULT_BET_CAP_ANTES: u64 = 100;
pub const MAX_BET_CAP_ANTES: u64 = 1000;
pub const DEFAULT_BUY_IN_CAP_ANTES: u64 = 200;
pub const MAX_BUY_IN_CAP_ANTES: u64 = 1000;
pub const DEFAULT_MAX_ROUNDS: u8 = 10;
pub const MIN_ROUNDS: u8 = 3;
pub const MAX_ROUNDS: u8 = 100;
/// 比牌 price in call units; the room creator picks 1..=MAX.
pub const DEFAULT_COMPARE_MULT: u64 = 2;
pub const MAX_COMPARE_MULT: u64 = 5;
pub const STRAIGHT_FLUSH_BONUS_ANTES: u64 = 10;
pub const LEOPARD_BONUS_ANTES: u64 = 20;

pub const MAX_BONUS_ANTES: u64 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BonusConfig {
    pub straight_flush: u64,
    pub leopard: u64,
}

impl Default for BonusConfig {
    fn default() -> Self {
        Self {
            straight_flush: STRAIGHT_FLUSH_BONUS_ANTES,
            leopard: LEOPARD_BONUS_ANTES,
        }
    }
}

impl BonusConfig {
    pub fn valid(self) -> bool {
        self.straight_flush <= MAX_BONUS_ANTES && self.leopard <= MAX_BONUS_ANTES
    }

    /// The multipliers a hand pays: a room opened before the cap keeps its
    /// stored config across restarts, so settlement applies the cap itself.
    pub fn capped(self) -> Self {
        Self {
            straight_flush: self.straight_flush.min(MAX_BONUS_ANTES),
            leopard: self.leopard.min(MAX_BONUS_ANTES),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HandConfig {
    pub ante: u64,
    pub max_rounds: u8,
    pub bonus: BonusConfig,
    /// Every card of this rank (2..=14) is a 赖子; `None` = natural deck.
    #[serde(default)]
    pub wild_rank: Option<u8>,
    /// The deck holds the small and big joker, both 赖子 (54 cards).
    #[serde(default)]
    pub jokers: bool,
    /// Whether a 顺金/豹子 made with a 赖子 collects the 喜钱 bonus.
    #[serde(default)]
    pub wild_bonus: bool,
    /// Rooms checkpointed before this setting existed priced 比牌 at two units.
    #[serde(default = "default_compare_mult")]
    pub compare_mult: u64,
    #[serde(default = "default_look_mult")]
    pub look_mult: u64,
    #[serde(default = "default_bet_cap_antes")]
    pub bet_cap_antes: u64,
    /// 五选三: five cards per seat, keep three, discards public. Absent
    /// (false) in an ordinary room.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub five_pick: bool,
}

fn default_compare_mult() -> u64 {
    DEFAULT_COMPARE_MULT
}

fn default_look_mult() -> u64 {
    DEFAULT_LOOK_MULT
}

fn default_bet_cap_antes() -> u64 {
    DEFAULT_BET_CAP_ANTES
}

impl HandConfig {
    pub fn wild(&self) -> rules::Wild {
        rules::Wild {
            rank: self.wild_rank,
            jokers: self.jokers,
        }
    }
    pub fn max_level(&self) -> u64 {
        self.ante * self.bet_cap_antes
    }
    /// Highest blind level (闷牌 bet) a raise may reach: the payment cap
    /// divided by the look multiplier, floored to whole antes, so a looked
    /// call at the top level still costs `look_mult` times the blind bet.
    pub fn level_cap(&self) -> u64 {
        self.ante * (self.bet_cap_antes / self.look_mult).max(1)
    }
    /// Largest single payment (call or 比牌) for a blind or looked player:
    /// the blind level cap times the player's multiplier, never above the
    /// room limit, so a looked payment is `look_mult` times a blind one.
    pub fn payment_cap(&self, looked: bool) -> u64 {
        (self.level_cap() * self.bet_multiplier(looked)).min(self.max_level())
    }
    pub fn bet_multiplier(&self, looked: bool) -> u64 {
        if looked {
            self.look_mult
        } else {
            1
        }
    }
    /// Cards dealt to each seat.
    pub fn hand_size(&self) -> usize {
        if self.five_pick {
            FIVE_PICK_DEALT
        } else {
            3
        }
    }
}

/// 五选三 deals this many cards to each seat.
pub const FIVE_PICK_DEALT: usize = 5;

pub fn min_stack(cfg: &HandConfig) -> u64 {
    cfg.ante + (cfg.ante * cfg.bet_multiplier(true)).min(cfg.max_level())
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Participant {
    pub seat: usize,
    pub stack_start: u64,
    /// The three cards the seat plays. 五选三: the best three of `dealt`
    /// until `keep` fixes them.
    pub cards: [Card; 3],
    /// 五选三: all five dealt cards in deal order; empty in a three-card room.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dealt: Vec<Card>,
    /// 五选三: the `dealt` slots of `cards` once fixed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<[u8; 3]>,
    /// The deal and wild rule are fixed. Rebuild once on first use after restore.
    #[serde(skip)]
    suggested_keep: std::sync::OnceLock<[u8; 3]>,
    pub value: HandValue,
    pub looked: bool,
    pub folded: bool,
    pub lost_compare: bool,
    pub contributed: u64,
    last_acted_round: u8,
}

impl Participant {
    pub fn active(&self) -> bool {
        !self.folded
    }
    /// The three cards are final: always in a three-card room.
    pub fn picked(&self) -> bool {
        self.dealt.is_empty() || self.keep.is_some()
    }
    /// 五选三: the slots and cards set aside once the pick is fixed.
    pub fn discards(&self) -> Option<([u8; 2], [Card; 2])> {
        let keep = self.keep?;
        let mut slots = (0..self.dealt.len() as u8).filter(|s| !keep.contains(s));
        let slots = [slots.next()?, slots.next()?];
        Some((slots, slots.map(|s| self.dealt[usize::from(s)])))
    }
    fn best_keep(&self, wild: rules::Wild) -> [u8; 3] {
        *self
            .suggested_keep
            .get_or_init(|| rules::best_three(&self.dealt, wild).0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Look,
    /// 五选三: keep these three `dealt` slots.
    Pick {
        keep: [u8; 3],
    },
    Call,
    Raise {
        level: u64,
    },
    Fold,
    Compare {
        target: usize,
    },
    AllIn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionError {
    NotInHand,
    HandFinished,
    NotYourTurn,
    AlreadyFolded,
    AlreadyLooked,
    InvalidRaise,
    CompareNotAllowed,
    AllInNotAllowed,
    InvalidTarget,
    InsufficientChips,
    /// 五选三: the looked seat must pick its three cards before betting.
    MustPick,
    InvalidPick,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LogEntry {
    ShowCards {
        seat: usize,
    },
    Ante {
        seat: usize,
        amount: u64,
    },
    Look {
        seat: usize,
    },
    /// 五选三: `seat`'s two discards, public from here on.
    Discard {
        seat: usize,
        slots: [u8; 2],
        cards: [String; 2],
    },
    Call {
        seat: usize,
        amount: u64,
    },
    Raise {
        seat: usize,
        level: u64,
        amount: u64,
    },
    Fold {
        seat: usize,
        timeout: bool,
    },
    Compare {
        seat: usize,
        target: usize,
        winner: usize,
        amount: u64,
    },
    AllInShowdown {
        seat: usize,
        amount: u64,
    },
    Showdown {
        seats: Vec<usize>,
    },
    PotAward {
        seats: Vec<usize>,
        amount: u64,
    },
    UncalledReturn {
        seat: usize,
        amount: u64,
    },
    Bonus {
        seat: usize,
        category: Category,
        amount: u64,
        payments: Vec<(usize, u64)>,
    },
    Win {
        seats: Vec<usize>,
        pot: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct Outcome {
    pub winners: Vec<usize>,
    pub showdown: bool,
    pub pot: u64,
    /// `(seat, net chips)` for every participant; sums to zero.
    pub deltas: Vec<(usize, i64)>,
    /// Separate from the pot; included in net deltas.
    pub bonus: Option<Bonus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct Bonus {
    pub seat: usize,
    pub category: Category,
    pub amount: u64,
    pub payments: Vec<(usize, u64)>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RaiseOption {
    pub level: u64,
    pub cost: u64,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct Legal {
    pub can_show_cards: bool,
    pub can_look: bool,
    /// 五选三: looked and still choosing; betting waits for the pick.
    pub can_pick: bool,
    pub can_fold: bool,
    pub your_turn: bool,
    pub call_cost: Option<u64>,
    pub raises: Vec<RaiseOption>,
    pub compare_cost: Option<u64>,
    pub compare_targets: Vec<usize>,
    /// Remaining stack, offered when it is no greater than the call price.
    pub all_in_cost: Option<u64>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Hand {
    pub cfg: HandConfig,
    pub players: Vec<Participant>,
    pub dealer_seat: usize,
    to_act: usize,
    pub round: u8,
    pub level: u64,
    pub pot: u64,
    pub log: Vec<LogEntry>,
    /// Both directions of each compare, for end-of-hand access.
    reveals: HashSet<(usize, usize)>,
    showdown_seats: Vec<usize>,
    /// Final raise followed by calls, in action order. Keep the multiplier
    /// at payment time: a blind player can still look after paying.
    final_bets: Option<Vec<FinalBet>>,
    pub outcome: Option<Outcome>,
    pub zk: Option<super::fairness::Stored>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct FinalBet {
    idx: usize,
    amount: u64,
    mult: u64,
}

enum AllInLayer {
    Return { idx: usize, amount: u64 },
    Award { eligible: Vec<usize>, amount: u64 },
}

/// The turn that spent a live seat's last chip and ended betting. `paid` is
/// what that turn put in, `required` the seat's call price at the time (a
/// compare counts as a full call) and `mark` the log length before it.
#[derive(Debug, Clone, Copy)]
struct Exhausted {
    idx: usize,
    paid: u64,
    required: u64,
    mark: usize,
}

impl Hand {
    /// `seats` = `(seat, stack)` for every dealt-in player, any order.
    /// `deck` must hold at least `cfg.hand_size() * seats.len()` cards.
    pub fn new(
        cfg: HandConfig,
        seats: &[(usize, u64)],
        dealer_seat: usize,
        deck: &[Card],
    ) -> Result<Self, ActionError> {
        let mut seats = seats.to_vec();
        seats.sort_by_key(|s| s.0);
        let size = cfg.hand_size();
        if seats.len() < 2 || deck.len() < seats.len() * size {
            return Err(ActionError::NotInHand);
        }
        let need = min_stack(&cfg);
        if seats.iter().any(|&(_, stack)| stack < need) {
            return Err(ActionError::InsufficientChips);
        }
        let players: Vec<Participant> = seats
            .iter()
            .enumerate()
            .map(|(i, &(seat, stack))| {
                let dealt = &deck[i * size..(i + 1) * size];
                let (keep, value) = if cfg.five_pick {
                    rules::best_three(dealt, cfg.wild())
                } else {
                    (
                        [0, 1, 2],
                        rules::evaluate_with(&[dealt[0], dealt[1], dealt[2]], cfg.wild()),
                    )
                };
                Participant {
                    seat,
                    stack_start: stack,
                    cards: keep.map(|s| dealt[usize::from(s)]),
                    dealt: if cfg.five_pick {
                        dealt.to_vec()
                    } else {
                        Vec::new()
                    },
                    keep: None,
                    suggested_keep: keep.into(),
                    value,
                    looked: false,
                    folded: false,
                    lost_compare: false,
                    contributed: cfg.ante,
                    last_acted_round: 0,
                }
            })
            .collect();
        let log = players
            .iter()
            .map(|p| LogEntry::Ante {
                seat: p.seat,
                amount: cfg.ante,
            })
            .collect();
        let dealer_idx = players
            .iter()
            .position(|p| p.seat == dealer_seat)
            .unwrap_or(0);
        let n = players.len();
        let pot = cfg.ante * n as u64;
        Ok(Self {
            cfg,
            dealer_seat: players[dealer_idx].seat,
            to_act: (dealer_idx + 1) % n,
            round: 1,
            level: cfg.ante,
            pot,
            log,
            reveals: HashSet::new(),
            showdown_seats: Vec::new(),
            final_bets: None,
            outcome: None,
            zk: None,
            players,
        })
    }

    pub fn finished(&self) -> bool {
        self.outcome.is_some()
    }

    pub fn to_act_seat(&self) -> Option<usize> {
        (!self.finished()).then(|| self.players[self.to_act].seat)
    }

    pub fn participant(&self, seat: usize) -> Option<&Participant> {
        self.players.iter().find(|p| p.seat == seat)
    }

    /// The most a folded `seat` can still lose: what it put in, plus the
    /// premium-hand bonus a sole winner collects from every other dealt seat
    /// (capped by its uncommitted stack, as settlement charges it).
    /// `None` while the seat may still win or bet.
    pub fn folded_exposure(&self, seat: usize) -> Option<u64> {
        let p = self.participant(seat).filter(|p| p.folded)?;
        let mult = if self.cfg.five_pick {
            0
        } else {
            let bonus = self.cfg.bonus.capped();
            bonus.straight_flush.max(bonus.leopard)
        };
        let bonus = self.cfg.ante.saturating_mul(mult);
        Some(p.contributed.saturating_add(bonus).min(p.stack_start))
    }

    fn idx(&self, seat: usize) -> Result<usize, ActionError> {
        self.players
            .iter()
            .position(|p| p.seat == seat)
            .ok_or(ActionError::NotInHand)
    }

    fn unit(&self, idx: usize) -> u64 {
        let looked = self.players[idx].looked;
        (self.level * self.cfg.bet_multiplier(looked)).min(self.cfg.payment_cap(looked))
    }

    fn compare_price(&self, idx: usize) -> u64 {
        let looked = self.players[idx].looked;
        (self.unit(idx) * self.cfg.compare_mult).min(self.cfg.payment_cap(looked))
    }

    fn active_count(&self) -> usize {
        self.players.iter().filter(|p| p.active()).count()
    }

    fn committed(&self, idx: usize) -> bool {
        self.final_bets
            .as_ref()
            .is_some_and(|bets| bets.iter().any(|b| b.idx == idx))
    }

    pub fn legal(&self, seat: usize) -> Legal {
        let Ok(idx) = self.idx(seat) else {
            return Legal::default();
        };
        let p = &self.players[idx];
        if self.finished() || p.folded {
            return Legal {
                can_show_cards: self.can_show_cards(seat),
                ..Legal::default()
            };
        }
        let mut legal = Legal {
            can_look: !p.looked,
            can_pick: p.looked && !p.picked(),
            can_fold: !self.committed(idx),
            ..Legal::default()
        };
        if self.to_act != idx {
            return legal;
        }
        legal.your_turn = true;
        if legal.can_pick {
            return legal;
        }
        let unit = self.unit(idx);
        let mult = self.cfg.bet_multiplier(p.looked);
        let available = p.stack_start - p.contributed;
        legal.call_cost = (unit <= available).then_some(unit);
        legal.all_in_cost = (unit >= available).then_some(available);
        if self.final_bets.is_some() {
            return legal;
        }
        let next = self.level / self.cfg.ante + 1;
        let max = (available / mult / self.cfg.ante).min(self.cfg.level_cap() / self.cfg.ante);
        legal.raises = (next..=max)
            .map(|m| m * self.cfg.ante)
            .map(|level| RaiseOption {
                level,
                cost: level * mult,
            })
            .collect();
        let compare_price = self.compare_price(idx);
        if self.round >= 2 && compare_price <= available {
            legal.compare_cost = Some(compare_price);
            legal.compare_targets = self
                .players
                .iter()
                .filter(|o| o.active() && o.seat != seat)
                .map(|o| o.seat)
                .collect();
        }
        legal
    }

    fn pay(&mut self, idx: usize, amount: u64) -> Result<(), ActionError> {
        let p = &mut self.players[idx];
        if p.stack_start < p.contributed + amount {
            return Err(ActionError::InsufficientChips);
        }
        p.contributed += amount;
        self.pot += amount;
        Ok(())
    }

    pub fn apply(&mut self, seat: usize, action: Action) -> Result<(), ActionError> {
        self.apply_inner(seat, action, false)
    }

    /// Turn clock expired: the player on turn folds.
    pub fn timeout(&mut self) -> Option<usize> {
        let seat = self.to_act_seat()?;
        self.apply_inner(seat, Action::Fold, true).ok()?;
        Some(seat)
    }

    fn apply_inner(
        &mut self,
        seat: usize,
        action: Action,
        timeout: bool,
    ) -> Result<(), ActionError> {
        if self.finished() {
            return Err(ActionError::HandFinished);
        }
        let idx = self.idx(seat)?;
        if self.players[idx].folded {
            return Err(ActionError::AlreadyFolded);
        }
        match action {
            Action::Look => {
                if self.players[idx].looked {
                    return Err(ActionError::AlreadyLooked);
                }
                self.players[idx].looked = true;
                self.log.push(LogEntry::Look { seat });
                // A pick fixed while blind (a won compare) is public now.
                self.log_discards(idx);
                return Ok(());
            }
            Action::Pick { keep } => {
                let p = &self.players[idx];
                let n = p.dealt.len() as u8;
                let distinct = keep[0] != keep[1] && keep[0] != keep[2] && keep[1] != keep[2];
                if !p.looked || p.picked() || !distinct || keep.iter().any(|&s| s >= n) {
                    return Err(ActionError::InvalidPick);
                }
                self.set_keep(idx, keep);
                self.log_discards(idx);
                return Ok(());
            }
            Action::Fold => {
                if self.committed(idx) {
                    return Err(ActionError::NotYourTurn);
                }
                self.players[idx].folded = true;
                self.log.push(LogEntry::Fold { seat, timeout });
                if self.active_count() == 1 {
                    self.finish_last_standing();
                } else if self.to_act == idx {
                    self.advance();
                }
                return Ok(());
            }
            _ => {}
        }
        if self.to_act != idx {
            return Err(ActionError::NotYourTurn);
        }
        if self.players[idx].looked && !self.players[idx].picked() {
            return Err(ActionError::MustPick);
        }
        let required = self.unit(idx);
        let mut exhausted = Exhausted {
            idx,
            paid: required,
            required,
            mark: self.log.len(),
        };
        match action {
            Action::Call => {
                let amount = self.unit(idx);
                self.pay(idx, amount)?;
                self.log.push(LogEntry::Call { seat, amount });
            }
            Action::Raise { level } => {
                let mult = self.cfg.bet_multiplier(self.players[idx].looked);
                let valid = self.final_bets.is_none()
                    && level > self.level
                    && level <= self.cfg.level_cap()
                    && level.is_multiple_of(self.cfg.ante);
                if !valid {
                    return Err(ActionError::InvalidRaise);
                }
                let amount = level * mult;
                self.pay(idx, amount)?;
                if self.players[idx].contributed == self.players[idx].stack_start {
                    self.final_bets = Some(Vec::new());
                }
                exhausted.paid = amount;
                self.level = level;
                self.log.push(LogEntry::Raise {
                    seat,
                    level,
                    amount,
                });
            }
            Action::Compare { target } => {
                if self.final_bets.is_some() || self.round < 2 {
                    return Err(ActionError::CompareNotAllowed);
                }
                let t = self.idx(target).map_err(|_| ActionError::InvalidTarget)?;
                if t == idx || self.players[t].folded {
                    return Err(ActionError::InvalidTarget);
                }
                let amount = self.compare_price(idx);
                self.pay(idx, amount)?;
                self.fix_pick(idx);
                self.fix_pick(t);
                let winner = self.resolve_compare(idx, t);
                self.log.push(LogEntry::Compare {
                    seat,
                    target,
                    winner,
                    amount,
                });
            }
            Action::AllIn => {
                let amount = self.players[idx].stack_start - self.players[idx].contributed;
                if self.unit(idx) < amount {
                    return Err(ActionError::AllInNotAllowed);
                }
                self.pay(idx, amount)?;
                exhausted.paid = amount;
                self.log.push(LogEntry::AllInShowdown { seat, amount });
                if self.final_bets.is_none() {
                    self.finish_showdown(Some(exhausted));
                    return Ok(());
                }
            }
            Action::Look | Action::Pick { .. } | Action::Fold => unreachable!(),
        }
        if let Some(bets) = &mut self.final_bets {
            let p = &self.players[idx];
            bets.push(FinalBet {
                idx,
                amount: exhausted.paid,
                mult: self.cfg.bet_multiplier(p.looked),
            });
            self.advance();
            return Ok(());
        }
        self.players[idx].last_acted_round = self.round;
        if self.active_count() == 1 {
            self.finish_last_standing();
        } else if self.players[idx].active()
            && self.players[idx].contributed == self.players[idx].stack_start
        {
            self.finish_showdown(Some(exhausted));
        } else {
            self.advance();
        }
        Ok(())
    }

    /// A tie eliminates the initiator. Record the pair for the result view;
    /// during play only the winner may see the other hand.
    fn resolve_compare(&mut self, idx: usize, t: usize) -> usize {
        let initiator_wins = rules::compare(&self.players[idx].value, &self.players[t].value)
            == std::cmp::Ordering::Greater;
        let (winner, loser) = if initiator_wins { (idx, t) } else { (t, idx) };
        self.players[loser].folded = true;
        self.players[loser].lost_compare = true;
        let (seat, target) = (self.players[idx].seat, self.players[t].seat);
        self.reveals.insert((seat, target));
        self.reveals.insert((target, seat));
        self.players[winner].seat
    }

    fn set_keep(&mut self, idx: usize, keep: [u8; 3]) {
        let wild = self.cfg.wild();
        let p = &mut self.players[idx];
        p.cards = keep.map(|s| p.dealt[usize::from(s)]);
        p.value = rules::evaluate_with(&p.cards, wild);
        p.keep = Some(keep);
    }

    /// 五选三: an undecided seat plays its best three from here on. A looked
    /// seat's discards become public; a blind seat's wait for its look.
    fn fix_pick(&mut self, idx: usize) {
        if self.players[idx].picked() {
            return;
        }
        let keep = self.players[idx].best_keep(self.cfg.wild());
        // Until a manual pick, cards and value already hold this suggestion.
        self.players[idx].keep = Some(keep);
        self.log_discards(idx);
    }

    fn log_discards(&mut self, idx: usize) {
        let p = &self.players[idx];
        if let (true, Some((slots, cards))) = (p.looked, p.discards()) {
            self.log.push(LogEntry::Discard {
                seat: p.seat,
                slots,
                cards: cards.map(Card::code),
            });
        }
    }

    /// The live seats' cards decide the hand: fix every open pick.
    fn fix_live_picks(&mut self) {
        for idx in 0..self.players.len() {
            if self.players[idx].active() {
                self.fix_pick(idx);
            }
        }
    }

    fn advance(&mut self) {
        let n = self.players.len();
        let mut next = (self.to_act + 1) % n;
        while self.players[next].folded {
            next = (next + 1) % n;
        }
        if self.final_bets.is_some() {
            if self.committed(next) {
                self.finish_showdown(None);
            } else {
                self.to_act = next;
            }
            return;
        }
        if self.players[next].last_acted_round >= self.round {
            self.round += 1;
            if self.round > self.cfg.max_rounds {
                self.round = self.cfg.max_rounds;
                self.finish_showdown(None);
                return;
            }
        }
        self.to_act = next;
    }

    /// Nobody else is left, so nothing is compared: an undecided winner's
    /// cards stay unshown unless the bonus (or a voluntary show) opens them.
    fn finish_last_standing(&mut self) {
        let winner = self
            .players
            .iter()
            .position(|p| p.active())
            .expect("one active player");
        self.settle(vec![winner], false, None);
    }

    fn finish_showdown(&mut self, exhausted: Option<Exhausted>) {
        self.fix_live_picks();
        let active: Vec<usize> = (0..self.players.len())
            .filter(|&i| self.players[i].active())
            .collect();
        let values: Vec<HandValue> = active.iter().map(|&i| self.players[i].value).collect();
        let winners = rules::showdown_winners(&values)
            .into_iter()
            .map(|w| active[w])
            .collect();
        self.showdown_seats = active.iter().map(|&i| self.players[i].seat).collect();
        self.log.push(LogEntry::Showdown {
            seats: self.showdown_seats.clone(),
        });
        self.settle(winners, true, exhausted);
    }

    /// `winners` = participant indices. Odd chips go to the first winner
    /// clockwise from the dealer.
    fn settle(&mut self, mut winners: Vec<usize>, showdown: bool, exhausted: Option<Exhausted>) {
        let n = self.players.len();
        let dealer_idx = self
            .players
            .iter()
            .position(|p| p.seat == self.dealer_seat)
            .unwrap_or(0);
        winners.sort_by_key(|&i| (i + n - dealer_idx - 1) % n);
        let (awards, pot_winners, returned) = if let Some(bets) = &self.final_bets {
            self.all_in_awards(dealer_idx, self.final_layers(bets, self.pot))
        } else if let Some(exhausted) = exhausted {
            self.all_in_awards(dealer_idx, self.all_in_layers(exhausted, self.pot))
        } else {
            let mut awards = vec![0; n];
            self.split_award(self.pot, &winners, &mut awards);
            (awards, winners.clone(), 0)
        };
        let mut deltas: Vec<(usize, i64)> = self
            .players
            .iter()
            .enumerate()
            .map(|(i, p)| (p.seat, awards[i] as i64 - p.contributed as i64))
            .collect();
        // A sole winning premium hand collects from every other dealt seat,
        // including folds. Only uncommitted table chips can pay; no debt,
        // wallet top-up or extra pot contribution is created. Ties pay none,
        // nor do hands made with a 赖子 unless the room enables it.
        // Table stakes run both ways: the winner collects from each seat at
        // most the uncommitted chips it holds itself, which is all that seat
        // could have collected from it. A short or all-in stack therefore
        // cannot take full bonuses from deep stacks while risking none.
        let bonus = if let [winner] = winners.as_slice() {
            let category = self.players[*winner].value.category;
            let mult = match category {
                // 五选三 pays no bonus, whatever an open room was created with.
                _ if self.cfg.five_pick => 0,
                _ if self.players[*winner].value.wild && !self.cfg.wild_bonus => 0,
                Category::StraightFlush => self.cfg.bonus.capped().straight_flush,
                Category::Leopard => self.cfg.bonus.capped().leopard,
                _ => 0,
            };
            let behind = {
                let w = &self.players[*winner];
                w.stack_start.saturating_sub(w.contributed)
            };
            if mult > 0 && behind > 0 {
                let due = self.cfg.ante.saturating_mul(mult).min(behind);
                let mut payments = Vec::with_capacity(n - 1);
                let mut amount = 0;
                for (i, p) in self.players.iter().enumerate() {
                    if i == *winner {
                        continue;
                    }
                    let paid = due.min(p.stack_start.saturating_sub(p.contributed));
                    deltas[i].1 -= paid as i64;
                    amount += paid;
                    payments.push((p.seat, paid));
                }
                deltas[*winner].1 += amount as i64;
                let seat = self.players[*winner].seat;
                self.fix_pick(*winner);
                // Public proof for the charge, even when everyone else folded.
                if !self.showdown_seats.contains(&seat) {
                    self.showdown_seats.push(seat);
                }
                self.log.push(LogEntry::Bonus {
                    seat,
                    category,
                    amount,
                    payments: payments.clone(),
                });
                Some(Bonus {
                    seat,
                    category,
                    amount,
                    payments,
                })
            } else {
                None
            }
        } else {
            None
        };
        let seats: Vec<usize> = pot_winners.iter().map(|&i| self.players[i].seat).collect();
        self.log.push(LogEntry::Win {
            seats: seats.clone(),
            pot: self.pot - returned,
        });
        self.outcome = Some(Outcome {
            winners: seats,
            showdown,
            pot: self.pot,
            deltas,
            bonus,
        });
    }

    /// `winners` is already ordered clockwise from the dealer.
    fn split_award(&self, amount: u64, winners: &[usize], awards: &mut [u64]) {
        let share = amount / winners.len() as u64;
        for &i in winners {
            awards[i] += share;
        }
        awards[winners[0]] += amount % winners.len() as u64;
    }

    /// Price the public pot layers if this seat spends its remaining chips
    /// and ends betting. The bot supplies its equity against each eligible
    /// opponent from public action reads and its own cards.
    pub(super) fn all_in_expected_payout(
        &self,
        seat: usize,
        equity_against: impl Fn(usize) -> f64,
    ) -> f64 {
        let idx = self.idx(seat).expect("acting seat");
        let p = &self.players[idx];
        let left = p.stack_start - p.contributed;
        let exhausted = Exhausted {
            idx,
            paid: left,
            required: self.unit(idx),
            mark: self.log.len(),
        };
        let layers = if let Some(bets) = &self.final_bets {
            let mut projected = bets.clone();
            projected.push(FinalBet {
                idx,
                amount: left,
                mult: self.cfg.bet_multiplier(p.looked),
            });
            self.final_layers(&projected, self.pot + left)
        } else {
            self.all_in_layers(exhausted, self.pot + left)
        };
        layers
            .into_iter()
            .map(|layer| match layer {
                AllInLayer::Return { idx: owner, amount } if owner == idx => amount as f64,
                AllInLayer::Award { eligible, amount } if eligible.contains(&idx) => {
                    let probability: f64 = eligible
                        .into_iter()
                        .filter(|&i| i != idx)
                        .map(|i| equity_against(self.players[i].seat))
                        .product();
                    probability * amount as f64
                }
                _ => 0.0,
            })
            .sum()
    }

    /// Splits `pot` (which already holds the exhausting payment) after
    /// `ex` ended betting: see the module notes. Levels are compared as
    /// fractions of the current level, scaled by `ex.required`, so blind,
    /// looked and capped prices line up.
    fn all_in_layers(&self, ex: Exhausted, pot: u64) -> Vec<AllInLayer> {
        let live = |i: usize| self.players[i].active();
        let cover = ex.paid.min(ex.required);
        // Each live opponent's payments since `ex.idx`'s previous turn, as
        // (payer, chips, scaled level that payment reached).
        let mut level = self.cfg.ante;
        let mut since: Vec<(usize, u64, u128)> = Vec::new();
        for entry in &self.log[..ex.mark] {
            let (seat, amount) = match *entry {
                LogEntry::Call { seat, amount } | LogEntry::Compare { seat, amount, .. } => {
                    (seat, amount)
                }
                LogEntry::Raise {
                    seat,
                    level: raised,
                    amount,
                } => {
                    level = raised;
                    (seat, amount)
                }
                LogEntry::AllInShowdown { seat, amount } => (seat, amount),
                _ => continue,
            };
            let Ok(payer) = self.idx(seat) else { continue };
            if payer == ex.idx {
                since.clear();
            } else if live(payer) {
                since.push((payer, amount, u128::from(level) * u128::from(ex.required)));
            }
        }
        let covered = u128::from(cover) * u128::from(level);
        self.split_layers(pot, &since, covered)
    }

    fn final_layers(&self, bets: &[FinalBet], pot: u64) -> Vec<AllInLayer> {
        let payments: Vec<_> = bets
            .iter()
            .map(|b| {
                let level =
                    u128::from(b.amount) * u128::from(self.cfg.look_mult) / u128::from(b.mult);
                (b.idx, b.amount, level)
            })
            .collect();
        let covered = payments.iter().map(|p| p.2).min().expect("opening raise");
        self.split_layers(pot, &payments, covered)
    }

    fn split_layers(
        &self,
        pot: u64,
        since: &[(usize, u64, u128)],
        covered: u128,
    ) -> Vec<AllInLayer> {
        // Chips of one payment below scaled level `x`.
        let below = |amount: u64, reached: u128, x: u128| -> u64 {
            if reached == 0 || x >= reached {
                amount
            } else {
                (u128::from(amount) * x / reached) as u64
            }
        };
        let mut layers = Vec::new();
        let mut side_total = 0;
        let mut thresholds: Vec<u128> = since
            .iter()
            .map(|&(_, _, reached)| reached)
            .filter(|&reached| reached > covered)
            .collect();
        thresholds.sort_unstable();
        thresholds.dedup();
        let mut previous = covered;
        for threshold in thresholds {
            let mut amount = 0;
            let mut payers: Vec<usize> = Vec::new();
            for &(payer, chips, reached) in since {
                if reached < threshold {
                    continue;
                }
                amount += below(chips, reached, threshold) - below(chips, reached, previous);
                if !payers.contains(&payer) {
                    payers.push(payer);
                }
            }
            previous = threshold;
            if amount == 0 {
                continue;
            }
            side_total += amount;
            layers.push(match payers.as_slice() {
                [only] => AllInLayer::Return { idx: *only, amount },
                _ => AllInLayer::Award {
                    eligible: payers,
                    amount,
                },
            });
        }
        // Folded seats' chips are dead money for the best live hand.
        let eligible: Vec<usize> = (0..self.players.len())
            .filter(|&i| self.players[i].active())
            .collect();
        layers.insert(
            0,
            AllInLayer::Award {
                eligible,
                amount: pot - side_total,
            },
        );
        layers
    }

    /// Keep original contributions and the gross pot for history and bonus
    /// exposure. Returns are payouts, not winnings or fresh bonus funds.
    fn all_in_awards(
        &mut self,
        dealer_idx: usize,
        layers: Vec<AllInLayer>,
    ) -> (Vec<u64>, Vec<usize>, u64) {
        let n = self.players.len();
        let mut awards = vec![0; n];
        let mut pot_winners = Vec::new();
        let mut returned = 0;
        for layer in layers {
            let (eligible, amount) = match layer {
                AllInLayer::Return { idx, amount } => {
                    awards[idx] += amount;
                    returned += amount;
                    self.log.push(LogEntry::UncalledReturn {
                        seat: self.players[idx].seat,
                        amount,
                    });
                    continue;
                }
                AllInLayer::Award { eligible, amount } => (eligible, amount),
            };
            let values: Vec<HandValue> = eligible.iter().map(|&i| self.players[i].value).collect();
            let mut layer_winners: Vec<usize> = rules::showdown_winners(&values)
                .into_iter()
                .map(|i| eligible[i])
                .collect();
            layer_winners.sort_by_key(|&i| (i + n - dealer_idx - 1) % n);
            self.split_award(amount, &layer_winners, &mut awards);
            self.log.push(LogEntry::PotAward {
                seats: layer_winners
                    .iter()
                    .map(|&i| self.players[i].seat)
                    .collect(),
                amount,
            });
            pot_winners.extend(layer_winners);
        }
        pot_winners.sort_unstable();
        pot_winners.dedup();
        pot_winners.sort_by_key(|&i| (i + n - dealer_idx - 1) % n);
        (awards, pot_winners, returned)
    }

    pub(super) fn own_or_compared(&self, viewer: Option<usize>, target: usize) -> bool {
        viewer.is_some_and(|seat| seat == target || self.reveals.contains(&(seat, target)))
    }

    pub fn can_show_cards(&self, seat: usize) -> bool {
        self.outcome
            .as_ref()
            .is_some_and(|outcome| outcome.winners.contains(&seat))
            && !self.showdown_seats.contains(&seat)
    }

    pub fn show_cards(&mut self, seat: usize) -> bool {
        if !self.can_show_cards(seat) {
            return false;
        }
        if let Ok(idx) = self.idx(seat) {
            self.fix_pick(idx);
        }
        self.showdown_seats.push(seat);
        self.log.push(LogEntry::ShowCards { seat });
        true
    }

    /// A loser could relay the winner's cards to someone still playing. Keep
    /// the direction of each comparison even if its winner later looks, folds
    /// or loses another compare. Own cards and public discards are independent.
    fn visible_participant(&self, viewer: Option<usize>, target: usize) -> Option<&Participant> {
        let p = self.participant(target)?;
        let visible = if self.finished() {
            self.own_or_compared(viewer, target) || self.showdown_seats.contains(&target)
        } else if viewer == Some(target) {
            p.looked || p.folded
        } else {
            p.lost_compare
                && self.own_or_compared(viewer, target)
                && self.log.iter().rev().any(|event| {
                    matches!(*event,
                        LogEntry::Compare { seat, target: other, winner, .. }
                        if Some(winner) == viewer && (seat == target || other == target)
                    )
                })
        };
        visible.then_some(p)
    }

    pub fn visible_cards(&self, viewer: Option<usize>, target: usize) -> Option<[Card; 3]> {
        self.visible_participant(viewer, target).map(|p| p.cards)
    }

    /// Every card dealt to `target` (five in 五选三) under the same rule as
    /// [`Self::visible_cards`].
    pub fn visible_dealt(&self, viewer: Option<usize>, target: usize) -> Option<&[Card]> {
        let p = self.visible_participant(viewer, target)?;
        Some(if p.dealt.is_empty() {
            &p.cards
        } else {
            &p.dealt
        })
    }

    /// 五选三: discards everyone may see (the seat looked and its pick is fixed).
    pub fn public_discards(&self, target: usize) -> Option<([u8; 2], [Card; 2])> {
        self.participant(target)
            .filter(|p| p.looked)
            .and_then(Participant::discards)
    }

    /// 五选三: the slots `target`'s three cards occupy in [`Self::visible_dealt`]
    /// (fixed, or the best three while undecided) and whether they are final.
    pub fn keep_slots(&self, target: usize) -> Option<([u8; 3], bool)> {
        let p = self.participant(target).filter(|p| !p.dealt.is_empty())?;
        Some(match p.keep {
            Some(keep) => (keep, true),
            None => (p.best_keep(self.cfg.wild()), false),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deal(stacks: &[u64]) -> Hand {
        let cfg = HandConfig {
            ante: 1,
            max_rounds: 1,
            bonus: BonusConfig {
                straight_flush: 0,
                leopard: 0,
            },
            wild_rank: None,
            jokers: false,
            wild_bonus: false,
            compare_mult: 2,
            look_mult: 2,
            bet_cap_antes: 500,
            five_pick: false,
        };
        let seats: Vec<_> = stacks.iter().copied().enumerate().collect();
        let deck = rules::full_deck();
        let cards: Vec<_> = "4s 2d 9c Qh 9h As 2s Qs Jc Ad 5s Ks Kc Th 6h"
            .split_whitespace()
            .map(|code| *deck.iter().find(|c| c.code() == code).unwrap())
            .collect();
        Hand::new(cfg, &seats, 0, &cards).unwrap()
    }

    #[test]
    fn game_rule_zjh_own_cards_open_on_look_and_stay_visible_at_showdown() {
        let mut h = deal(&[100; 3]);
        let own = h.players[1].cards;
        assert_eq!(h.visible_dealt(Some(1), 1), None);
        h.apply(1, Action::Look).unwrap();
        assert_eq!(h.visible_dealt(Some(1), 1), Some(own.as_slice()));
        for seat in [1, 2, 0] {
            h.apply(seat, Action::Call).unwrap();
        }
        assert!(h.finished());
        assert_eq!(h.visible_dealt(Some(1), 1), Some(own.as_slice()));
    }

    #[test]
    fn game_rule_zjh_opponent_and_spectator_see_only_live_hands_at_showdown() {
        let mut h = deal(&[100; 3]);
        h.apply(1, Action::Look).unwrap();
        h.apply(1, Action::Call).unwrap();
        h.apply(2, Action::Fold).unwrap();
        for viewer in [Some(0), None] {
            assert_eq!(h.visible_dealt(viewer, 1), None);
            assert_eq!(h.visible_dealt(viewer, 2), None);
        }
        h.apply(0, Action::Call).unwrap();
        assert!(h.finished());
        for viewer in [Some(0), None] {
            assert_eq!(
                h.visible_dealt(viewer, 1),
                Some(h.players[1].cards.as_slice())
            );
            assert_eq!(h.visible_dealt(viewer, 2), None);
        }
    }

    #[test]
    fn game_rule_zjh_ace_high_wins_the_pot_with_one_looked_call() {
        let mut h = deal(&[100; 3]);
        h.apply(1, Action::Look).unwrap();
        for seat in [1, 2, 0] {
            h.apply(seat, Action::Call).unwrap();
        }
        // A-Q-9 beats Q-J-2 and 9-4-2. Three antes plus calls of 2, 1 and 1.
        assert_eq!(h.players[1].value.category, Category::HighCard);
        assert_eq!(h.players[1].value.keys, [14, 12, 9]);
        let outcome = h.outcome.unwrap();
        assert!(outcome.showdown);
        assert_eq!(outcome.winners, [1]);
        assert_eq!(outcome.pot, 7);
        assert_eq!(outcome.deltas, [(0, -2), (1, 4), (2, -2)]);
    }

    #[test]
    fn compare_loser_waits_for_result_even_if_winner_later_folds_or_loses() {
        let mut h = deal(&[100; 5]);
        h.cfg.max_rounds = 3;
        for seat in [1, 2, 3, 4, 0] {
            h.apply(seat, Action::Call).unwrap();
        }
        h.apply(1, Action::Look).unwrap();
        h.apply(1, Action::Compare { target: 0 }).unwrap();
        assert_eq!(h.visible_cards(Some(0), 0), Some(h.players[0].cards));
        assert_eq!(h.visible_cards(Some(1), 0), Some(h.players[0].cards));
        assert_eq!(h.visible_cards(Some(0), 1), None);
        assert_eq!(h.visible_cards(None, 0), None);

        let mut folded = h.clone();
        folded.apply(1, Action::Fold).unwrap();
        assert!(!folded.finished());
        assert_eq!(folded.visible_dealt(Some(0), 1), None);

        // Seat 1 beats seat 2 as the target, then loses to seat 3.
        h.apply(2, Action::Compare { target: 1 }).unwrap();
        h.apply(3, Action::Compare { target: 1 }).unwrap();
        assert!(!h.finished());
        assert_eq!(h.visible_cards(Some(3), 1), Some(h.players[1].cards));
        assert_eq!(h.visible_cards(Some(1), 2), Some(h.players[2].cards));
        assert_eq!(h.visible_cards(Some(1), 3), None);
        for viewer in [Some(0), Some(2), Some(4), None] {
            assert_eq!(h.visible_cards(viewer, 1), None);
        }
        h.apply(4, Action::Fold).unwrap();
        assert!(h.finished());
        for seat in [0, 2, 3] {
            assert_eq!(h.visible_cards(Some(seat), 1), Some(h.players[1].cards));
            assert_eq!(h.visible_cards(Some(1), seat), Some(h.players[seat].cards));
        }
        assert_eq!(h.visible_cards(Some(0), 3), None);
        assert_eq!(h.visible_cards(Some(4), 1), None);
        assert_eq!(h.visible_cards(None, 1), None);
    }

    #[test]
    fn five_pick_loser_only_gets_public_discards_when_blind_winner_looks() {
        let cfg = HandConfig {
            five_pick: true,
            max_rounds: 3,
            ..deal(&[100; 3]).cfg
        };
        let mut h =
            Hand::new(cfg, &[(0, 100), (1, 100), (2, 100)], 0, &rules::full_deck()).unwrap();
        for seat in [1, 2, 0] {
            h.apply(seat, Action::Call).unwrap();
        }
        h.apply(1, Action::Compare { target: 0 }).unwrap();
        assert!(h.visible_dealt(Some(1), 1).is_none());
        assert_eq!(h.visible_dealt(Some(1), 0).unwrap().len(), 5);
        assert_eq!(h.visible_dealt(Some(0), 0).unwrap().len(), 5);
        assert!(h.visible_dealt(Some(0), 1).is_none());
        assert!(h.public_discards(1).is_none());
        h.apply(1, Action::Look).unwrap();
        assert!(h.public_discards(1).is_some());
        assert!(h.visible_dealt(Some(0), 1).is_none());
        assert!(h.visible_cards(Some(0), 1).is_none());
        h.apply(2, Action::Fold).unwrap();
        assert_eq!(h.visible_dealt(Some(0), 1).unwrap().len(), 5);
        assert!(h.visible_dealt(Some(2), 1).is_none());
    }

    #[test]
    fn last_seat_shove_waits_even_at_round_limit() {
        let mut h = deal(&[173, 1000, 1000, 1000, 1000]);
        for seat in 1..=4 {
            h.apply(seat, Action::Look).unwrap();
            h.apply(
                seat,
                if seat % 2 == 1 {
                    Action::Call
                } else {
                    Action::Fold
                },
            )
            .unwrap();
        }
        h.apply(0, Action::Raise { level: 172 }).unwrap();
        assert_eq!(h.pot, 181);
        assert_eq!(h.to_act_seat(), Some(1));
        assert!(!h.legal(0).can_fold);
        assert_eq!(h.apply(0, Action::Fold), Err(ActionError::NotYourTurn));
        assert_eq!(h.legal(1).call_cost, Some(344));
        assert!(h.legal(1).raises.is_empty());
        assert_eq!(
            h.apply(1, Action::Raise { level: 173 }),
            Err(ActionError::InvalidRaise)
        );
        assert_eq!(
            h.apply(1, Action::Compare { target: 0 }),
            Err(ActionError::CompareNotAllowed)
        );
        assert!(h.showdown_seats.is_empty());
        let mut folded = h.clone();
        folded.apply(3, Action::Fold).unwrap();
        assert_eq!(folded.timeout(), Some(1));
        let result = folded.outcome.unwrap();
        assert!(!result.showdown);
        assert_eq!(result.deltas[0], (0, 8));
        h.apply(1, Action::Call).unwrap();
        assert_eq!(h.to_act_seat(), Some(3));
        h.apply(3, Action::Call).unwrap();
        let result = h.outcome.unwrap();
        assert!(result.showdown);
        assert_eq!(result.pot, 869);
        assert_eq!(result.deltas.iter().map(|p| p.1).sum::<i64>(), 0);
        assert!(!h
            .log
            .iter()
            .any(|e| matches!(e, LogEntry::UncalledReturn { .. })));
        assert_eq!(
            result.deltas,
            vec![(0, -173), (1, -347), (2, -1), (3, 522), (4, -1)]
        );
    }

    #[test]
    fn short_responses_cover_only_their_share() {
        let mut h = deal(&[41, 101, 61]);
        h.apply(1, Action::Raise { level: 100 }).unwrap();
        h.apply(2, Action::AllIn).unwrap();
        assert_eq!(h.to_act_seat(), Some(0));
        h.apply(0, Action::AllIn).unwrap();
        assert_eq!(
            h.outcome.unwrap().deltas.iter().map(|p| p.1).sum::<i64>(),
            0
        );
        assert!(h.log.iter().any(|e| matches!(
            e,
            LogEntry::UncalledReturn {
                seat: 1,
                amount: 40
            }
        )));
        for amount in [123, 40] {
            assert!(h
                .log
                .iter()
                .any(|e| matches!(e,LogEntry::PotAward{amount:a,..} if *a==amount)));
        }
    }

    #[test]
    fn ordinary_raise_and_short_all_in_keep_existing_prices() {
        let mut h = deal(&[41, 102]);
        h.apply(1, Action::Raise { level: 100 }).unwrap();
        assert!(h.legal(1).can_fold);
        h.apply(0, Action::AllIn).unwrap();
        assert!(h.outcome.unwrap().showdown);
        assert!(h.log.iter().any(|e| matches!(
            e,
            LogEntry::UncalledReturn {
                seat: 1,
                amount: 60
            }
        )));
    }
}
