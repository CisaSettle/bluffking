# Texas Hold'em: free in the browser, source in this repository

[中文](../德州扑克/) · [All games](../) · [Repository home](../../)

BluffKing Texas Hold'em runs in a phone or desktop browser with no download. This page lists all of the game's source in this repository: the rules engine, dealing and dealing proofs, the table bots and the solver.

## Play

- [Practise against AI as a guest](https://app.bluffking.ai/games/poker?mode=bot&currency=practice&lang=en): 1–8 AI opponents, equity and pot-odds hints on by default, and a hand-by-hand replay afterwards.
- Choose a practice table (including your seat) · [Heads-up](https://app.bluffking.ai/games/poker?lang=en&mode=bot&currency=practice&seats=2) · [6 seats](https://app.bluffking.ai/games/poker?lang=en&mode=bot&currency=practice&seats=6) · [9 seats](https://app.bluffking.ai/games/poker?lang=en&mode=bot&currency=practice&seats=9)
- [View public Texas Hold'em tables](https://app.bluffking.ai/lobby?game=poker&lang=en). Sign in with a free account to take a seat. Check the lobby to see who is playing. Bots may fill empty seats.
- [Rules and friend rooms](https://bluffking.ai/en/product/poker/). Sign in to host a 2–9 seat friend table with optional bots.
- [Equity, outs and pot-odds calculators](https://bluffking.ai/en/tools/): no login.

Every table uses virtual chips. Practice chips and gold beans have no cash value and cannot be bought, topped up or cashed out.

## Where the source is

| Looking for | Location |
|---|---|
| The rules of a hand: blinds, betting rounds, side pots, showdown | [`engine/src/game/`](../../engine/src/game) · [`round.rs`](../../engine/src/round.rs) · [`betting.rs`](../../engine/src/betting.rs) |
| Hand ranking | [`engine/src/eval.rs`](../../engine/src/eval.rs) |
| Short Deck Hold'em | [`engine/src/shortdeck.rs`](../../engine/src/shortdeck.rs) · [`game-rules/shortdeck/`](../../server-integration/game-rules/shortdeck) |
| Equity, draws, preflop ranges, post-hand advice | [`engine/src/solver/`](../../engine/src/solver) |
| Postflop solver (Discounted-CFR) | [`gto-solver/`](../../gto-solver) · endpoint source [`gto_solve.rs`](../../server-integration/gto_solve.rs) |
| Default dealing: the sealed dealer process | [`sealed_dealer.rs`](../../server-integration/sealed_dealer.rs) · [`pf_dealing.rs`](../../server-integration/pf_dealing.rs) |
| Dealing proof format and verification | [`mental-poker/src/pf2.rs`](../../mental-poker/src/pf2.rs) · [`pf_verify`](../../mental-poker/src/bin/pf_verify.rs) |
| Advanced encrypted dealing (opt-in, all-human tables) | [`mental-poker/src/crypto_real/`](../../mental-poker/src/crypto_real) · browser side [`mp-wasm/`](../../mp-wasm) |
| Table-bot decision code and policy data | [`holdem-bots/`](../../server-integration/holdem-bots) |
| Anti-collusion methodology | [`docs/anti-collusion.md`](../../docs/anti-collusion.md) |

## Verify a hand yourself

In default dealing the dealer locks an encrypted, shuffled standard deck and commits to it before the hand, player seeds decide the public order, shown cards are opened with decryption proofs and unshown cards stay encrypted. The dealer process knows the cards; the proof shows that the hand came from the deck locked before it started.

```bash
# Generate a demo hand and verify it offline
cargo run -p mental-poker --bin pf_demo_hand | cargo run -p mental-poker --bin pf_verify -- -
# Verify a saved proof file
cargo run -p mental-poker --bin pf_verify -- --hand bundle.json
```

For the scope and limits of advanced encrypted dealing see the [trust boundary](https://bluffking.ai/en/blog/advanced-encrypted-dealing/) and the [audit notes](../../audits/cross-vendor-ai-audit.html).
