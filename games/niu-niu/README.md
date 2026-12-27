# Niu Niu (牛牛, Bull Bull): free in the browser, source in this repository

[中文](../牛牛/) · [All games](../) · [Repository home](../../)

BluffKing Niu Niu (Bull Bull, also written Niuniu or Dou Niu) runs in a phone or desktop browser with no download. This page lists all of the game's source in this repository: rules, the hand state machine and dealing proofs.

## Play

- [Practise against AI as a guest](https://app.bluffking.ai/games/niuniu?mode=bot&currency=practice&lang=en): five cards each, three making a multiple of ten and the other two giving your score.
- [View public Niu Niu tables](https://app.bluffking.ai/lobby?game=niuniu&lang=en). Sign in with a free account to take a seat. Check the lobby to see who is playing. Bots may fill empty seats.
- [Rules and friend rooms](https://bluffking.ai/en/product/niuniu/). Sign in to host a 2–6 player friend room with banker bidding.

Every table uses virtual chips. Practice chips and gold beans have no cash value and cannot be bought, topped up or cashed out.

## Where the source is

| Looking for | Location |
|---|---|
| Hand types and bull scoring | [`niuniu/rules.rs`](../../server-integration/game-rules/niuniu/rules.rs) |
| Hand state machine: banker bid, bet, reveal, settlement | [`niuniu/hand.rs`](../../server-integration/game-rules/niuniu/hand.rs) |
| Deal positions and proofs, including number-only rooms | [`niuniu/fairness.rs`](../../server-integration/game-rules/niuniu/fairness.rs) |
| Offline verification of a dealing transcript | [`mental-poker/src/niuniu_transcript.rs`](../../mental-poker/src/niuniu_transcript.rs) · [`pf_verify`](../../mental-poker/src/bin/pf_verify.rs) |
| Rules shared by banker games such as Sangong and Lao Yan Cai | [`game-rules/banker/`](../../server-integration/game-rules/banker) |

Files under `server-integration/` are unmodified server source published for reading; they are not a standalone build. The room runtime, wallet and ledger code stay closed.

## Verify a hand yourself

Niu Niu reuses the Hold'em shuffle and decryption proofs: five consecutive cards per seat in ascending seat order. Number-only rooms deal the same 52-card deck in order and skip 10, J, Q and K; the proof opens every position up to the last dealt card, so the skipped cards are shown to be tens and face cards. Only completed hands can be opened.

```bash
cargo run -p mental-poker --bin pf_verify -- --hand bundle.json
```
