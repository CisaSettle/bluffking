use super::{HandResult, PotResult};
use crate::PlayerId;
use std::collections::HashMap;

/// Deduct cash Hold'em rake from contested pots and reconcile each stack.
pub fn collect(result: &mut HandResult, bb: u32, button: u8, seats: &HashMap<PlayerId, u8>) -> u32 {
    collect_charged(result, bb, button, seats).0
}

/// [`collect`], also returning how much of the rake each winner paid (the
/// reduction of their award, keyed by player id). A table with bots credits
/// its host only the share human winners paid: a bot's chips are not backed
/// by any wallet, so crediting the rake a bot pays would mint beans.
pub fn collect_charged(
    result: &mut HandResult,
    bb: u32,
    button: u8,
    seats: &HashMap<PlayerId, u8>,
) -> (u32, HashMap<u64, u32>) {
    let mut paid = HashMap::new();
    if result.board.count() < 3 {
        return (0, paid);
    }
    let base: u64 = result
        .pots
        .iter()
        .filter(|pot| !pot.is_refund)
        .map(|pot| u64::from(pot.amount.0))
        .sum();
    let rake = (base / 10).min(u64::from(bb) * 5 / 3);
    if rake == 0 {
        return (0, paid);
    }

    let position = |pid: PlayerId| (seats[&pid] + 10 - button - 1) % 10;
    let mut processed = 0_u64;
    let mut charged = 0_u64;
    for pot in result.pots.iter_mut().filter(|pot| !pot.is_refund) {
        processed += u64::from(pot.amount.0);
        let cumulative = (u128::from(rake) * u128::from(processed) / u128::from(base)) as u64;
        let fee = (cumulative - charged) as u32;
        charged = cumulative;
        if fee == 0 {
            continue;
        }
        let net = pot.amount.0 - fee;
        if let Some(runs) = result.run_twice.as_mut() {
            let first_net = net / 2 + net % 2;
            if let Some(first) = runs.first_pots.iter_mut().find(|p| p.index == pot.index) {
                resize_award(first, first_net, &position);
            }
            if let Some(second) = runs.second_pots.iter_mut().find(|p| p.index == pot.index) {
                resize_award(second, net / 2, &position);
            }
            for winner in &mut pot.winners {
                winner.amount_won.0 = [&runs.first_pots, &runs.second_pots]
                    .into_iter()
                    .filter_map(|pots| pots.iter().find(|p| p.index == pot.index))
                    .flat_map(|p| p.winners.iter())
                    .filter(|w| w.player_id == winner.player_id)
                    .map(|w| w.amount_won.0)
                    .sum();
            }
            pot.amount.0 = net;
        } else {
            resize_award(pot, net, &position);
        }
    }

    let mut awarded = HashMap::<u64, u32>::new();
    for winner in result.pots.iter().flat_map(|pot| &pot.winners) {
        *awarded.entry(winner.player_id.inner()).or_default() += winner.amount_won.0;
    }
    for (&player, previous) in &mut result.chips_awarded {
        let now = awarded.get(&player).copied().unwrap_or(0);
        let charged = *previous - now;
        *result.final_stacks.get_mut(&player).expect("settled stack") -= charged;
        *previous = now;
        if charged > 0 {
            paid.insert(player, charged);
        }
    }
    (rake as u32, paid)
}

fn resize_award(pot: &mut PotResult, net: u32, position: &impl Fn(PlayerId) -> u8) {
    pot.amount.0 = net;
    let winners = pot.winners.len() as u32;
    if winners == 0 {
        return;
    }
    pot.winners.sort_by_key(|winner| position(winner.player_id));
    for (index, winner) in pot.winners.iter_mut().enumerate() {
        winner.amount_won.0 = net / winners + u32::from((index as u32) < net % winners);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::{PotWinner, RunTwiceResult};
    use crate::{BoardCards, Chips, Street};

    fn pot(index: usize, player_id: PlayerId, amount: u32, is_refund: bool) -> PotResult {
        PotResult {
            index,
            amount: Chips(amount),
            eligible_player_ids: vec![player_id],
            winners: vec![PotWinner {
                player_id,
                amount_won: Chips(amount),
            }],
            is_refund,
        }
    }

    #[test]
    fn charges_the_combined_contested_pots_once_and_excludes_refunds() {
        let a = PlayerId::new(1);
        let b = PlayerId::new(2);
        let seats = HashMap::from([(a, 1), (b, 4)]);
        let board = BoardCards {
            flop: Some(["2h", "3s", "4d"].map(|card| crate::card::parse_card(card).unwrap())),
            ..BoardCards::empty()
        };
        let mut hand = HandResult {
            deck_seed: [0; 32],
            board: BoardCards::empty(),
            pots: vec![
                pot(0, a, 121, false),
                pot(1, b, 50, false),
                pot(2, b, 30, true),
            ],
            chips_awarded: HashMap::from([(1, 121), (2, 80), (3, 0)]),
            final_stacks: HashMap::from([(1, 130), (2, 80), (3, 0)]),
            actions: Vec::new(),
            showdown: Vec::new(),
            show_order: Vec::new(),
            folded_hole_cards: HashMap::new(),
            run_twice: None,
            seven_deuce: Vec::new(),
            premium_hand: Vec::new(),
            bounty_topups: HashMap::new(),
            host_insurance: Vec::new(),
        };
        assert_eq!(collect(&mut hand, 10, 4, &seats), 0);
        hand.board = board.clone();
        let mut uncapped = hand.clone();
        assert_eq!(collect(&mut uncapped, 25, 4, &seats), 17);

        hand.pots[0].winners = vec![
            PotWinner {
                player_id: a,
                amount_won: Chips(61),
            },
            PotWinner {
                player_id: b,
                amount_won: Chips(60),
            },
        ];
        hand.chips_awarded = HashMap::from([(1, 61), (2, 140), (3, 0)]);
        hand.final_stacks = HashMap::from([(1, 70), (2, 140), (3, 0)]);
        hand.run_twice = Some(RunTwiceResult {
            from_street: Street::Flop,
            second_board: board,
            first_pots: vec![
                pot(0, a, 61, false),
                pot(1, b, 25, false),
                pot(2, b, 30, true),
            ],
            second_pots: vec![pot(0, b, 60, false), pot(1, b, 25, false)],
            second_showdown: Vec::new(),
        });
        let (rake, paid) = collect_charged(&mut hand, 10, 4, &seats);
        assert_eq!(rake, 16);
        assert_eq!(paid, HashMap::from([(1, 6), (2, 10)]));
        assert_eq!(
            hand.pots.iter().map(|p| p.amount.0).collect::<Vec<_>>(),
            [110, 45, 30]
        );
        let runs = hand.run_twice.unwrap();
        assert_eq!(runs.first_pots[0].amount.0, 55);
        assert_eq!(runs.second_pots[0].amount.0, 55);
        assert_eq!(runs.first_pots[1].amount.0, 23);
        assert_eq!(runs.second_pots[1].amount.0, 22);
        assert_eq!(runs.first_pots[2].amount.0, 30);
        assert_eq!(
            hand.chips_awarded,
            HashMap::from([(1, 55), (2, 130), (3, 0)])
        );
        assert_eq!(
            hand.final_stacks,
            HashMap::from([(1, 64), (2, 130), (3, 0)])
        );
    }
}
