//! Generator for `server/src/bot/push_fold_table.rs`: the deepest stack, in
//! big blinds, at which each of the 169 hand classes open-jams first in with
//! one to eight players still to act.
//!
//! ## What this is
//!
//! An approximate equilibrium of a SIMPLIFIED jam-or-fold game, not a solve of
//! real hold'em and never to be called GTO:
//!
//! * every stack is the same `S` big blinds, blinds 0.5 / 1, no ante;
//! * the first player in either jams or folds;
//! * the players behind answer in turn by calling or folding, and at most one
//!   of them calls (a caller with players still behind needs one more point
//!   of equity per such player instead of modelling overcalls);
//! * a called jam is decided by the engine's own 169 x 169 all-in equity
//!   matrix (`engine::solver::preflop_cfr::EquityMatrix`), ranges weighted by
//!   combinations with no card removal.
//!
//! Both sides are found by fictitious play: each round every class takes its
//! best response to the other side's average strategy so far, and the average
//! is the answer. A class jams at `S` when its average jam frequency is at
//! least one half.
//!
//! ## Run
//!
//! ```text
//! cargo run -p engine --example gen_push_fold > server/src/bot/push_fold_table.rs
//! ```
//! Deterministic: fixed equity seeds, fixed round count, canonical class order.

use engine::solver::preflop_cfr::{EquityMatrix, N_CLASSES};
use engine::solver::{all_hand_keys, combos_for_key};

const ROUNDS: usize = 400;
const MIN_STACK: u32 = 2;
const MAX_STACK: u32 = 20;
const MAX_BEHIND: usize = 8;
/// Extra equity a caller needs for each player still to act behind it.
const OVERCALL_MARGIN: f64 = 0.01;

/// Blind already posted by the `i`-th of `behind` players to act after the
/// jammer: the last is the big blind, the one before it the small blind.
fn posted_behind(i: usize, behind: usize) -> f64 {
    if i + 1 == behind {
        1.0
    } else if i + 2 == behind {
        0.5
    } else {
        0.0
    }
}

/// Blind the jammer has posted: with one player behind it is the small blind.
fn posted_jammer(behind: usize) -> f64 {
    if behind == 1 {
        0.5
    } else {
        0.0
    }
}

/// Equity of `class` against the classes of `range` (frequency per class).
fn equity_vs(eq: &EquityMatrix, combos: &[f64], class: usize, range: &[f64]) -> Option<f64> {
    let (mut total, mut weight) = (0.0, 0.0);
    for v in 0..N_CLASSES {
        let w = range[v] * combos[v];
        if w > 0.0 {
            total += w * eq.get(class, v);
            weight += w;
        }
    }
    (weight > 0.0).then(|| total / weight)
}

fn jam_classes(eq: &EquityMatrix, combos: &[f64], stack: f64, behind: usize) -> Vec<bool> {
    let all: f64 = combos.iter().sum();
    let hero_posted = posted_jammer(behind);
    let mut jam = vec![0.3; N_CLASSES];
    let mut call = vec![vec![0.1; N_CLASSES]; behind];
    for round in 0..ROUNDS {
        let t = round as f64;
        // Callers answer the jammer's average range.
        let mut call_now = vec![vec![0.0; N_CLASSES]; behind];
        for (i, answer) in call_now.iter_mut().enumerate() {
            let posted = posted_behind(i, behind);
            let pot = 2.0 * stack + 1.5 - hero_posted - posted;
            let need =
                (stack - posted) / pot + OVERCALL_MARGIN * (behind - 1 - i) as f64;
            for (class, slot) in answer.iter_mut().enumerate() {
                let e = equity_vs(eq, combos, class, &jam).unwrap_or(1.0);
                *slot = f64::from(u8::from(e > need));
            }
        }
        // The jammer answers the callers' average ranges.
        let call_share: Vec<f64> = call
            .iter()
            .map(|range| {
                range
                    .iter()
                    .zip(combos)
                    .map(|(freq, n)| freq * n)
                    .sum::<f64>()
                    / all
            })
            .collect();
        let mut jam_now = vec![0.0; N_CLASSES];
        for (class, slot) in jam_now.iter_mut().enumerate() {
            let mut reach = 1.0;
            let mut value = 0.0;
            for i in 0..behind {
                let posted = posted_behind(i, behind);
                let e = equity_vs(eq, combos, class, &call[i]).unwrap_or(0.5);
                let called = e * (stack + 1.5 - posted) - (1.0 - e) * (stack - hero_posted);
                value += reach * call_share[i] * called;
                reach *= 1.0 - call_share[i];
            }
            value += reach * 1.5;
            *slot = f64::from(u8::from(value > 0.0));
        }
        for class in 0..N_CLASSES {
            jam[class] = (jam[class] * t + jam_now[class]) / (t + 1.0);
            for i in 0..behind {
                call[i][class] = (call[i][class] * t + call_now[i][class]) / (t + 1.0);
            }
        }
    }
    jam.into_iter().map(|freq| freq >= 0.5).collect()
}

fn main() {
    let keys = all_hand_keys();
    let combos: Vec<f64> = keys.iter().map(|k| f64::from(combos_for_key(k))).collect();
    let eq = EquityMatrix::build(&keys);
    let mut table = vec![vec![0u32; N_CLASSES]; MAX_BEHIND];
    for (row, behind) in table.iter_mut().zip(1..=MAX_BEHIND) {
        for stack in MIN_STACK..=MAX_STACK {
            let jams = jam_classes(&eq, &combos, f64::from(stack), behind);
            for (deepest, jam) in row.iter_mut().zip(jams) {
                if jam {
                    *deepest = stack;
                }
            }
        }
    }
    println!("//! Generated by `cargo run -p engine --example gen_push_fold`; do not edit.");
    println!("//! Row = players still to act behind the first player in (1..=8), column =");
    println!("//! hand class in `engine::solver::all_hand_keys` order (pairs AA..22, suited");
    println!("//! AKs..32s, offsuit AKo..32o). Value = deepest equal stack in big blinds");
    println!("//! ({MIN_STACK}..={MAX_STACK}) at which the class open-jams in the simplified jam-or-fold");
    println!("//! game of that example; 0 = never.");
    println!();
    println!("pub(super) const DEEPEST_JAM_BB: [[u8; 169]; {MAX_BEHIND}] = [");
    for row in &table {
        println!("    [");
        for chunk in row.chunks(13) {
            let line: Vec<String> = chunk.iter().map(|v| v.to_string()).collect();
            println!("        {},", line.join(", "));
        }
        println!("    ],");
    }
    println!("];");
}
