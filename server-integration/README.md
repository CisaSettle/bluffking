# Server integration — AGPL §13 Corresponding Source

This directory holds the **network-integration source** of the deployed public
postflop solver endpoint, provided so the AGPL §13 "Corresponding Source" offer
covers the *whole combined work reached over the network* (ADR-072 §3a), not
just the library.

## Directory map · 目录一览

| Path | Contents | 内容 |
|---|---|---|
| [`game-rules/`](game-rules/) | Rules, hand evaluation and state machines for the card, mahjong and board games | 牌类、麻将和棋类的规则、牌型判定和牌局状态机 |
| [`zjh/`](zjh/) | Zha Jin Hua rules, hand state machine and dealing proof | 炸金花规则、牌局状态机和发牌证明 |
| [`sealed_dealer.rs`](sealed_dealer.rs) · [`sealed_dealer/`](sealed_dealer/) | The default Hold'em dealer process | 德州扑克默认发牌进程 |
| [`pf_dealing.rs`](pf_dealing.rs) · [`card_proofs.rs`](card_proofs.rs) | Player-seed exchange and deck proofs shared by card games | 牌类共用的玩家种子交换和牌堆证明 |
| [`holdem-bots/`](holdem-bots/) | Texas Hold'em bot strategy and frozen policies | 德州扑克 AI 策略和策略数据 |
| [`zjh-bots/`](zjh-bots/) | Zha Jin Hua bot strategy and self-play rig | 炸金花 AI 策略和自对弈程序 |
| [`dealer-rooms/`](dealer-rooms/) | Big & Small and roulette rooms: wagers, roster, draw, settlement, signed evidence | 押大小和轮盘房间：下注、名单、开奖、结算和签名证据 |
| [`solo/`](solo/) | Solo game flow, solo roulette and marble machine | 单人游戏流程、单人轮盘和弹珠机 |
| [`baccarat/`](baccarat/) · [`blackjack/`](blackjack/) · [`tenhalf/`](tenhalf/) | Rules for Baccarat, Blackjack and Ten and a Half | 百家乐、21点和十点半的规则 |
| [`gto_solve.rs`](gto_solve.rs) | The deployed solver endpoint | 线上求解器接口 |
| `texas-h5-Cargo.toml` · `texas-h5-Cargo.lock` | The exact build inputs of the deployed solver | 线上求解器的确切构建输入 |

To find one game, use the [game index](../games/). 按游戏查找见[游戏索引](../games/)。

## Game rules

`game-rules/` contains the exact source for board moves, card ranking,
hand state machines, and variant-specific scoring. Shared banker rules and
mahjong claim resolution are included. Some files reference private server
types and are published for inspection. The room runtime and wallet storage are outside the rules directory. The independently buildable
[draw verifier](../draw-games/verifier) and [card proof library](../mental-poker)
cover random draws and supported dealing transcripts respectively.

## Texas Hold’em bot strategy

[holdem-bots/](holdem-bots/) contains the table-bot decision code, frozen
preflop policies, opponent adaptation, learning and policy export tools.

## Zha Jin Hua (炸金花) bot strategy

[zjh-bots/](zjh-bots/) contains the table-bot decision code and the self-play
rig that measures it against a learning opponent.

## Dealer rooms: Big & Small (押大小) and roulette (轮盘)

[dealer-rooms/](dealer-rooms/) holds the deployed server source that accepts
wagers, locks the round and settles in Big & Small (Sic Bo) rooms and roulette
friend rooms, copied unchanged from the server at each release tag:

- `game_hub/dealer.rs` — the shared dealer table (it also runs Baccarat and
  Fish Prawn Crab rooms): one actor per room, wager admission (`admit_bet`
  checks the stake limits, the bettor's wager revision and the round's draw
  commitment the wager names), the gold-bean stake reservation call, the betting
  deadline, settlement and the boundary checkpoints.
- `game_hub/dealer_round.rs` — the round state every dealer room shares:
  wagers, the bettors' browser seeds, the result and the per-bettor deltas.
- `game_hub/dealer_evidence.rs` — the signed evidence chain. Every accepted
  wager revision gets a signed acceptance, written to `dealer_wager_evidence` in
  the same transaction as the wager's checkpoint. When betting closes the room
  signs the roster (salted hashes of the active acceptances and every bettor's
  seed, sorted), stamped no earlier than the round's latest acceptance, into
  `dealer_round_evidence`. A round with wagers ends with one signed settlement
  or void.
  `round_proof` is the handler behind `GET /api/history/sicbo-round-proof` and
  `GET /api/history/roulette-round-proof`.
- `game_hub/dealer_bots.rs` — AI co-bettors. They have no user row, wallet or
  ledger entries; their stacks are cosmetic.
- `game_hub/dealer_tip.rs` — croupier tips: a fixed bean price that buys
  presentation only; the draw, odds and wagers are unaffected.
- `sicbo/` and `roulette/` — the two rooms: the server-seed commitment at
  round open, the draw from that seed and the seeds in the locked roster, the
  payouts through `draw_games::sicbo` / `draw_games::roulette`, and the bettor
  receipts. `sicbo/mod.rs` also credits the Big & Small bean jackpot.
- `draw_fairness.rs` — loads the Ed25519 evidence signing key, signs evidence
  and serves its public key at `GET /api/history/draw-evidence-key`.
- `schema/` — the migrations behind the evidence storage: `0225` creates the
  signing-key table, `0230` the original Big & Small evidence tables, and `0306`
  renames them to `dealer_round_evidence` / `dealer_wager_evidence` with a
  `game` column so roulette rooms share them.

Roulette friend rooms carry the same signed chain as Big & Small rooms, with
kinds `roulette-wager-v1`, `roulette-roster-v1`, `roulette-settled-v1` and
`roulette-void-v1`. A signed-in bettor can recover their own acceptance, the
roster and the settled or voided round from
`GET /api/history/roulette-round-proof?round_id=UUID` and check them with
`draw-verify --evidence-key TRUSTED_KEY_HEX` (see
[`draw-games/`](../draw-games/)). Older unsigned roulette proofs remain
verifiable.

Solo roulette and the marble machine are published beside `solo/casual.rs`:
`solo/roulette.rs` and `solo/marbles.rs` (stake validation and draws through
`draw_games::roulette` and `draw_games::marbles`), `solo/engine.rs`
(admission, idempotent replies and resends) and `solo/mod.rs` (the solo game
interface and the one-play flow).

These files are a source offer, not a build target. They reference closed
server modules: the bean ledger and its in-memory reservations, the checkpoint
writer, the game hub, the solo batch writer, authentication and the router.
Wallet and ledger internals stay private.

押大小房间和轮盘好友房受理下注、封盘锁定名单、开奖和结算的服务端源码在
[dealer-rooms/](dealer-rooms/)，按发布标签原样同步：共用的庄家桌
（`game_hub/dealer.rs`，下注受理与额度、修订号和本轮承诺核对）、轮次状态、
签名证据链（每个受理的下注修订都有签名凭证；封盘时签名名单，含有效凭证的加盐
哈希和全部下注者的种子；有下注的轮次以一条签名结算或作废结束）、AI 陪玩、打赏、两款
房间本身、证据签名模块，以及建立签名密钥表和 `dealer_round_evidence` /
`dealer_wager_evidence` 证据表的迁移。轮盘好友房与押大小使用同一条签名证据链
（`roulette-wager-v1`、`roulette-roster-v1`、`roulette-settled-v1`、
`roulette-void-v1`），登录的下注人可通过
`GET /api/history/roulette-round-proof?round_id=UUID` 取回本人凭证、名单及结算或
作废证明，用 `draw-verify --evidence-key TRUSTED_KEY_HEX` 核对；更早的未签名轮盘
证明仍可验证。单人轮盘和弹珠机的规则
（`solo/roulette.rs`、`solo/marbles.rs`）及单人引擎
（`solo/engine.rs`、`solo/mod.rs`）与 `solo/casual.rs` 放在一起。这些文件是源码
公开，不是可单独构建的目标：它们引用金豆账本与预留、检查点写入、游戏大厅、
单人批量写入、登录和路由等闭源模块。钱包和账本内部实现保持私有。

## Files

- `gto_solve.rs` — the exact `POST /api/tools/poker/solve` axum handler as
  deployed (rate-limit / memory-gate / concurrency / cache / §13 source-offer
  logic). It is the endpoint that reaches the AGPL `gto-solver` crate over the
  network.
- `sealed_dealer.rs` — the **sealed dealer** as deployed: the separate process
  that deals every default (non-mental-poker) Hold'em hand. It is published for
  transparency so anyone can read exactly what it does: it locks an encrypted,
  verifiably shuffled standard deck (`mental-poker` `pf2`, `pf-shuffle-v2`) and
  commits to it before the hand, lets the players' seeds decide the final
  order, never publishes its seed, sends each
  human player's hole cards straight to that player's browser over its own
  WebSocket (they never pass through the game-server process), releases board
  and contested showdown cards only when the game reaches those stages, and
  hands the completed deck to the game server after settlement for the owner's
  private hand review. It is a single trusted dealer, **not** mental poker: the
  dealer process itself holds the deck. For dealing that no server can read, see
  `mental-poker/` (`crypto_real`). Like `gto_solve.rs` it is a source offer, not a
  build target: it references closed server modules (`protocol`,
  `session_registry`, `runtime_checkpoint`, `outbound`). Its one submodule under
  `sealed_dealer/` is published with it: `authorization.rs` (the game-process signature
  every internal game-server-to-dealer request must carry).
- `zjh/` — the **Zha Jin Hua (炸金花) dealer** as deployed, published for the
  same transparency reason as `sealed_dealer.rs`:
  - `zjh/fairness.rs` — per-hand deal state: draws a fresh master seed, locks an
    encrypted, verifiably shuffled standard deck (`mental-poker` `pf2_zjh`,
    scheme `zjh-pf-shuffle-v2`; the game, hand id and frozen seat roster are
    bound into the deck context) and publishes only its commitment before any
    player seed exists; runs the two-round player-seed commit → reveal exchange
    (seats that commit but do not reveal are recorded as `withheld_seats`);
    derives the final card order from the commitment and the revealed seeds;
    and after the hand builds the proof bundle (shuffle proof plus decryption
    proofs only for cards that were already shown). The master seed is never
    published.
  - `zjh/hand.rs` + `zjh/rules.rs` — the pure hand state machine and hand
    ranking. `Hand::new` gives the i-th dealt seat (ascending seat order, the
    same roster bound into the commitment) cards `3i, 3i+1, 3i+2` of the final
    deck order. For natural-deck rooms the closed room module converts each
    `mental-poker` card id (rank-major, `id % 4` indexing ♠♥♦♣) to a ZJH card
    with rank `id / 4 + 2` and the same physical suit, remapped to ZJH's
    internal ♠♥♣♦ index (`[0, 1, 3, 2][id % 4]`); `fairness::bundle` checks every
    opened card against the stored hand with `card_id::id_to_card`. 大小王
    (joker) rooms use the `card_proof` `zjh-jokers` id space instead:
    suit-major ♠♥♣♦ × 2..A, then 52 = small joker, 53 = big joker.
  - `pf_dealing.rs` — the player-seed commitment/reveal bookkeeping
    (`SeedInputs`, `client_seed_commitment`) shared with Hold'em's sealed dealer.
  - `card_proofs.rs` — the generic `mental-poker` `card_proof` deck pool and
    receipts used by 大小王 (joker) ZJH rooms and other card games.

  Like the dealer above, the ZJH dealer is a single trusted dealer, **not**
  mental poker: the server holds the deck while the hand runs, and the proofs
  show that the committed standard deck was neither swapped nor re-ordered after
  the commitment. These files are a source offer, not a build target: they
  reference closed server modules (`rate_limit`, `db_writer`, `app_state`,
  `auth`, `protocol`, `session_registry`, the generic card-room hub that creates
  the pending deal, advances the exchange and takes the final deck order at deal
  time, and the ZJH room/bot modules, and the room clock).

### Game outcome source

The files below are copied directly from the server at the source revision
identified by each release tag. They can be read as source without the rest of
the hosted server. Wallet and ledger services, and the rooms of games not listed
under [`dealer-rooms/`](dealer-rooms/), are private. Source inspection
shows how the rules work. A public source snapshot alone cannot authenticate
an individual result or identify the binary running online.

以下文件从每个发布标签对应的服务端版本直接同步。可查阅实际开奖、牌面判定
和派彩规则。钱包和账本服务，以及押大小、轮盘之外其他游戏的房间服务保持私有。公开源码可用于核对规则，单凭源码无法
验证某一局的随机结果或确认线上运行的二进制。

| Game / 游戏 | Server source / 服务端源码 |
| --- | --- |
| Baccarat / 百家乐 | [Rules](baccarat/rules.rs): eight-deck shuffle, burn, refill threshold, drawing tableau, hand result and payouts |
| Roulette / 轮盘 | [Rules](../draw-games/verifier/src/roulette.rs): uniform pocket draw and payouts; [friend rooms](dealer-rooms/roulette/room.rs) and [solo play](solo/roulette.rs) |
| Slots / 老虎机 | [Rules](../draw-games/verifier/src/slots.rs): cell draws, cascades, free spins and paytable |
| Fruit Machine / 水果机 | [Rules](../draw-games/verifier/src/fruit.rs): weighted stops, bonus lights, double and payouts |
| Marble Machine / 弹珠机 | [Rules](../draw-games/verifier/src/marbles.rs): pin paths, pocket sets and payouts; [solo play](solo/marbles.rs) |
| Claw Machine / 抓娃娃 | [Rules](../draw-games/verifier/src/claw.rs): catch radius, catch chance and prizes |
| Call/Fold, Lucky Draw, 2048 / 跟弃、幸运抽奖、2048 | [Draws and rewards](solo/casual.rs), [2048 board replay](../draw-games/verifier/src/puzzle2048.rs) |
| Blackjack / 21 点 | [Hand rules](blackjack/hand.rs), [shared deck proofs](card_proofs.rs) |
| Ten and a Half / 十点半 | [Hand rules and opening dice](tenhalf/hand.rs), [shared deck proofs](card_proofs.rs) |
| Big & Small / 押大小 | [Dice proof, payouts, and bonus prize](../draw-games/verifier/src/sicbo.rs); [rooms](dealer-rooms/sicbo/room.rs) |
| Fish Prawn Crab, scratch cards and number lotteries / 鱼虾蟹、刮刮乐和数字彩票 | [Draw rules and offline verifier](../draw-games/) |

Solo rounds use the shared precommitted seed and player-seed protocol.
Baccarat shuffles with `OsRng` inside its rules module. The Big & Small bonus
is replayed from the wager seed using a separate deterministic stream.

## Deployed dependency reference

- `texas-h5-Cargo.lock` (U47) — the **deployed server binary's exact dependency
  resolution**, i.e. the §13 reproduce artifact. It pins every version — including
  the git-pinned `postflop-solver` commit — as actually built and deployed. Use
  *this* lockfile (not the OSS repo's root `Cargo.lock`, which resolves only the
  published crates) to reconstruct the deployed combined work.
- `texas-h5-Cargo.toml` (U47) — the deployed server workspace manifest, provided
  **for reference only**. It lists a `server` workspace member that is the closed
  BluffKing server and is **not published** here; it documents how the published
  crates (`engine`, `mental-poker`, `gto-solver`) sit inside the deployed
  workspace, and is not buildable as-is from this repo.

## The four parts of the combined work

(1) the pinned AGPL `postflop-solver` (declared in `gto-solver/Cargo.toml`, its
exact commit resolved in `server-integration/texas-h5-Cargo.lock`), (2) the
`gto-solver/` wrapper crate, (3) this `gto_solve.rs` endpoint, and (4) the
`engine/` crate the wrapper links.

## Why this file is a source offer, not a build target (U50)

`gto_solve.rs` is a **source offer**, not a workspace member. It references
sibling modules of the closed BluffKing server (its axum router, rate-limit
store, etc.) that are not published, so **this repo's workspace does not compile
it** — nothing here builds `gto_solve.rs` on its own. That is expected for a §13
offer of the *combined* work rather than a standalone crate.

To compile the exact deployed handler, a downstream would drop `gto_solve.rs`
into a server crate that supplies those sibling modules and resolve it against
`texas-h5-Cargo.lock` (which pins `gto-solver` + `postflop-solver` at the deployed
versions). We intentionally do **not** vendor a synthetic wrapper crate around it
here — that would ship a fork of the closed server's private module surface. The
draw rules and offline verifier are published in [`draw-games/`](../draw-games),
and the Big & Small and roulette room source in [`dealer-rooms/`](dealer-rooms/).
The site, clients and other server integration modules remain closed.
