<div align="center">

# BluffKing — Poker &amp; Draw Games

**Pure-Rust poker rules, equity / post-hand solvers and verifiable dealing, plus public lottery/dice draw rules and an offline proof verifier.**

**免注册人机练习 · Guest bot practice** [德州扑克 Texas Hold'em](https://app.bluffking.ai/games/poker?mode=bot&currency=practice&lang=zh) · [炸金花 Zha Jin Hua](https://app.bluffking.ai/games/zjh?mode=bot&currency=practice&lang=zh) · [牛牛 Niu Niu](https://app.bluffking.ai/games/niuniu?mode=bot&currency=practice&lang=zh)

**查看公开桌 · Public tables** [德州扑克 Texas Hold'em](https://app.bluffking.ai/lobby?game=poker&lang=zh) · [炸金花 Zha Jin Hua](https://app.bluffking.ai/lobby?game=zjh&lang=zh) · [牛牛 Niu Niu](https://app.bluffking.ai/lobby?game=niuniu&lang=zh)

免费网页版，免下载，不涉及真钱。登录免费账号后可入座。是否有其他真人在桌以大厅为准，空位可能由 AI 补齐。

Sign in with a free account to take a seat. Bots may fill empty seats.

按游戏找源码：[德州扑克](games/德州扑克/) · [炸金花](games/炸金花/) · [牛牛](games/牛牛/) · [全部游戏 All games](games/)

中文入口页：[德州扑克网页版](https://cisasettle.github.io/bluffking/texas-holdem/) · [炸金花网页版](https://cisasettle.github.io/bluffking/zha-jin-hua/) · [牛牛网页版](https://cisasettle.github.io/bluffking/niu-niu/)

[![License: AGPL v3](https://img.shields.io/badge/License-AGPL_v3-blue.svg)](LICENSE)
[![Rust 2021](https://img.shields.io/badge/Rust-2021-orange.svg)](https://www.rust-lang.org)

English · [中文](#中文)

</div>

---
<a id="english"></a>

## English

> [!NOTE]
> **This is the open-source subset of [BluffKing](https://bluffking.ai)** — a fair, **no-real-money** game center funded by memberships, offering Texas Hold'em alongside mahjong, card, board, dice and casual games on the web, Telegram, iOS and Android. These crates are the poker **engine**, the **verifiable ("mental poker") dealing**, and the **postflop CFR solver** behind its Texas Hold'em tables and public poker tools; the game server (except [the Hold’em bot strategy](server-integration/holdem-bots/), its sealed dealer, published as [`server-integration/sealed_dealer.rs`](server-integration/sealed_dealer.rs), its Zha Jin Hua dealer in [`server-integration/zjh/`](server-integration/zjh), the Big & Small and roulette room source in [`server-integration/dealer-rooms/`](server-integration/dealer-rooms), plus [server game outcome rules](server-integration/#game-outcome-source) and the draw proof verifier in [`draw-games/`](draw-games)), web/mobile clients, and website stay closed-source. Running at **[bluffking.ai](https://bluffking.ai)**, which offers this repo as the AGPL §13 Corresponding Source for the solver it serves. Its real server-blind cryptography (`crypto_real`) is **live in production for opt-in all-human "engine-blind" tables** with player-held shares. See the historical cross-vendor review and the current limits in the audit notes below.

### Find it fast

| I want to… | Go to |
|---|---|
| Find the source for one game | [`games/`](games/) — every game with its rule source, checking tool and play link |
| Read about one game | [Texas Hold'em](games/texas-holdem/) · [Zha Jin Hua](games/zha-jin-hua/) · [Niu Niu](games/niu-niu/) |
| Verify a dealt hand offline | [`mental-poker/`](mental-poker) — `pf_verify` |
| Verify a lottery, dice, baccarat or roulette result | [`draw-games/verifier/`](draw-games/verifier) — `draw-verify` |
| Use the poker rules engine or equity calculator | [`engine/`](engine) |
| Solve a postflop spot | [`gto-solver/`](gto-solver) |
| Read how the table bots decide | [`holdem-bots/`](server-integration/holdem-bots/) · [`zjh-bots/`](server-integration/zjh-bots/) |
| Read the server rule source for other games | [`server-integration/`](server-integration/) |
| Point an AI assistant or coding agent at this repository | [`llms.txt`](llms.txt) · [`AGENTS.md`](AGENTS.md) |

### Play in the browser

Play free in a phone or desktop browser without downloads or real money. Bot practice opens the settings without registration. Sign in with a free account to take a seat at a public table or host a friend room. Check the lobby to see who is playing. Bots may fill empty seats.

- **Texas Hold'em** · [Guest bot practice](https://app.bluffking.ai/games/poker?mode=bot&currency=practice&lang=en) · [View public tables](https://app.bluffking.ai/lobby?game=poker&lang=en) · [About](https://bluffking.ai/en/product/poker/). Host a 2–9 seat friend table with optional bots.
- **Zha Jin Hua (炸金花, Chinese three-card poker)** · [Guest bot practice](https://app.bluffking.ai/games/zjh?mode=bot&currency=practice&lang=en) · [View public tables](https://app.bluffking.ai/lobby?game=zjh&lang=en) · [About](https://bluffking.ai/en/product/zjh/). Host a 2–10 player friend room.
- **Niu Niu (牛牛, Bull Bull)** · [Guest bot practice](https://app.bluffking.ai/games/niuniu?mode=bot&currency=practice&lang=en) · [View public tables](https://app.bluffking.ai/lobby?game=niuniu&lang=en) · [About](https://bluffking.ai/en/product/niuniu/). Host a 2–6 player friend room with banker bidding.

Looking for a free Texas Hold'em practice site with no real money? Bot tables show equity and pot-odds hints by default, and the [equity, outs and pot-odds calculators](https://bluffking.ai/en/tools/) need no login. Practice chips and gold beans have no cash value and cannot be bought, topped up or cashed out. See [how it compares with other free Hold'em sites](https://bluffking.ai/en/blog/free-holdem-sites-no-real-money/).

### What's here

| Crate | What it is |
|---|---|
| [`engine/`](engine) | Pure poker-logic crate. `GameHand` plays one complete hand end-to-end (blinds → flop/turn/river → side pots → result). Also hosts a Monte-Carlo **equity** estimator and a local **post-hand solver/coach**. No IO, no async, no DB — the same ruleset drives live play and deterministic replay. |
| [`mental-poker/`](mental-poker) | Verifiable dealing: the default Hold'em scheme (`pf2`, `pf-shuffle-v2`) — the dealer locks an encrypted, verifiably shuffled standard deck and commits to it before the deal, player seeds decide the public order, and shown cards are opened with decryption proofs while unshown cards stay encrypted — plus the **offline verifier** `pf_verify` and its fixture generator `pf_demo_hand`. Also includes the real **server-blind** crypto path (re-encryption mixnet, player-held decryption shares and multiplayer recovery) that powers the live *engine-blind* tables (open-source and independently verifiable, with a historical cross-vendor audit). Depends on `engine` only for the `Card` type. |
| [`mp-wasm/`](mp-wasm) | A `wasm-bindgen` surface over `mental_poker::crypto_real` (the real server-blind path) so a browser can run the verifiable dealing locally. A detached crate with its own workspace. |
| [`gto-solver/`](gto-solver) | Wraps the open-source **AGPL-3.0** `postflop-solver` (Discounted-CFR) behind BluffKing engine types (ADR-012); powers the free public `POST /api/tools/poker/solve` study tool. Its AGPL dependency is why this repo is AGPL-3.0. |
| [`draw-games/verifier/`](draw-games/verifier) | Shared deterministic lottery, scratch-card, Sicbo, Roulette, Fish Prawn Crab and Baccarat rules, the signed room evidence chain, local seed verification, and the network-free `draw-verify` CLI. Detached workspace; used by the backend code in this snapshot. |

### Anti-collusion methodology

[`docs/anti-collusion.md`](docs/anti-collusion.md) ([中文](docs/anti-collusion.zh.md)) describes how the live tables look for collusion, chip dumping, multi-accounting and automated play: the signals, the statistical method, the safeguards against false positives, the known limits, and a reading list of public research and regulator standards. Numeric thresholds are withheld and the detector code is not part of this repository.

### Lottery and dice draws

[`draw-games/`](draw-games) publishes the inputs, draw algorithms and prize rules for SSQ, Daletou, TOTO, Mark Six, Happy8, Fucai3D, Miaomiao, scratch cards, Sicbo, Fish Prawn Crab and Baccarat. Number draws combine a precommitted server seed and sorted purchase contributions. Scratch cards and solo Sicbo combine a precommitted server seed with a browser-generated player seed. Sic Bo rooms commit a server seed before betting; when betting closes the operator signs the roster of active wagers, including every bettor’s seed, and rolls from the committed seed and the bettors' seeds listed in it. A signed receipt confirms the bettor’s own wager and seed are in the roster. The verifier cannot tell an operator-added seed from a human one, so compare the seed count with the human bettors; the operator can still refuse a wager or void a round. Roulette friend rooms carry the same signed chain (`roulette-wager-v1`, `roulette-roster-v1`, `roulette-settled-v1`, `roulette-void-v1`); older unsigned roulette proofs remain verifiable. The server source that accepts wagers, locks the roster, draws and settles in both rooms is in [`server-integration/dealer-rooms/`](server-integration/dealer-rooms); it references closed modules and is a source offer, not a standalone build. Fish Prawn Crab signs the roster and rolls like Sic Bo. Baccarat mixes seated players’ seeds into the shuffle and reveals the shuffle proof after retirement. Baccarat room proofs open only dealt cards against the shoe committed before betting. The server holds the shoe. Solo Roulette, Slots, Fruit Machine, Claw and 2048 use the solo draw proof protocol. The shared [`verifier/`](draw-games/verifier) crate builds independently and replays proofs without a server.

Scheduled draws use `bluffking-lottery-local-v6-instant`. Download the proof after the draw from My tickets and compare it with the purchase receipt. See the [live release manifest](https://app.bluffking.ai/release-components.json) and the [protocol and verifier guide](draw-games/index.html).

```bash
cargo build --locked --manifest-path draw-games/verifier/Cargo.toml
./draw-games/verifier/target/debug/draw-verify proof.json --receipt pre-draw-receipt.json
```

### Why verifiable dealing

A trustworthy card game should let a player check, after the hand, that the cards
they were dealt followed from inputs committed *before* the hand — rather than
simply trusting the operator. In `mental-poker`'s default scheme the dealer commits
to an encrypted, verifiably shuffled deck before the hand, player seeds fix the
public order, and shown cards are opened with decryption proofs; anyone can re-run
the offline verifier on a hand's bundle to confirm the deal followed from the
committed inputs (tamper-evidence + reproducibility). The
`crypto_real` path provides stronger secrecy for unshown hole cards within the
advanced encrypted-dealing hand — **live for the engine-blind table class** (ADR-070), open-source, with a historical cross-vendor audit. Open-sourcing this is the point: fairness you can verify
beats fairness you are told to trust.

Advanced encrypted dealing assumes one trusted operator and has delivery and recovery limits; it does not prove a remote binary or prevent operator censorship or settlement manipulation. See the current [trust boundary](https://bluffking.ai/en/blog/advanced-encrypted-dealing/).

### Build &amp; verify

```bash
cargo build                              # engine + mental-poker + gto-solver (no DB, no services — network only for the one pinned git dependency on first fetch) [U54]
cargo clippy --workspace -- -D warnings
cargo fmt --all -- --check
cargo deny check                         # supply-chain gate (advisories + licenses)
```

**Cross-vendor AI audit + how to verify:** [`audits/cross-vendor-ai-audit.html`](audits/cross-vendor-ai-audit.html) — the historical review, current privacy boundaries and how to run the default verifier.

`mental-poker` ships two binaries — `pf_verify` and `pf_demo_hand`
(`cargo run -p mental-poker --bin pf_verify -- --help`). `mp-wasm` targets `wasm32-unknown-unknown` — build it from inside the crate (see its `Cargo.toml`).

The offline verifier `pf_verify` is the runnable fairness check: it checks a
Hold'em hand's verification bundle (shuffle proof, player seeds, decryption
proofs) and prints the proven cards; `pf_demo_hand` emits a real, verifiable
fixture to pipe into it. Neither needs a database. The crates carry no unit or integration test
suite; the upstream project verifies behavior with one end-to-end suite
against the running game.

### License, trademark, third-party

- **BluffKing code:** AGPL-3.0-only — see [`LICENSE`](LICENSE).
- **Brand:** the **BluffKing** name, logo, and visual identity are **not**
  licensed with the code — see [`TRADEMARKS.md`](TRADEMARKS.md). Forks must rebrand.
- **Dependencies:** mostly permissive (MIT / Apache-2.0 / BSD-3-Clause), with
  ONE copyleft exception — the `gto-solver` crate depends on the **AGPL-3.0**
  `postflop-solver` (pinned commit), which is why this repo is AGPL-3.0. See
  [`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md).

> The upstream service that uses these crates is a separate, **closed-source**
> product. The project owner may dual-license its own code. The
> [GTOpen training patch](server-integration/holdem-bots/scripts/gtopen/) carries
> its Apache-2.0 license. For the AGPL-covered code, §13 means that if you run a modified version as a network
> service, you must offer your users the corresponding source.

### Contributing &amp; security

See [`CONTRIBUTING.md`](CONTRIBUTING.md) (note the contributor inbound-terms
section) and [`SECURITY.md`](SECURITY.md).

---
<a id="中文"></a>

## 中文

> [!NOTE]
> **这是 [BluffKing](https://bluffking.ai) 的开源子集** —— BluffKing 是一个**不涉及真钱**、靠会员服务盈利的公平游戏中心,提供德州扑克以及麻将、棋牌、骰子与休闲游戏(网页、Telegram、iOS 与 Android)。这些 crate 是其德州扑克牌桌与公开扑克工具背后的扑克 **引擎**、**可验证("mental poker")发牌** 与 **翻后 CFR 求解器**;游戏服务器(其中的[德州扑克 AI 策略](server-integration/holdem-bots/)及密封发牌进程除外,已作为 [`server-integration/sealed_dealer.rs`](server-integration/sealed_dealer.rs) 公开,炸金花发牌见 [`server-integration/zjh/`](server-integration/zjh),押大小与轮盘房间源码见 [`server-integration/dealer-rooms/`](server-integration/dealer-rooms),[服务端开奖核心](server-integration/#game-outcome-source)及 [`draw-games/`](draw-games) 的开奖证明验证器)、Web/移动客户端与官网保持闭源。线上运行于 **[bluffking.ai](https://bluffking.ai)**,该站将本仓库作为其求解器的 AGPL §13 对应源码对外提供。它的真实服务端盲发密码学(`crypto_real`)已在生产环境 **为可选的全真人「engine-blind」牌桌启用**，解密份额由玩家设备持有。下文链接的审计说明收录历史复核和当前机制的边界。

### 快速找到

| 我想… | 去这里 |
|---|---|
| 找某一款游戏的源码 | [`games/`](games/)：每款游戏的规则源码、核验工具和试玩入口 |
| 看某一款游戏的说明 | [德州扑克](games/德州扑克/) · [炸金花](games/炸金花/) · [牛牛](games/牛牛/) |
| 离线核验一手牌的发牌 | [`mental-poker/`](mental-poker)：`pf_verify` |
| 核验彩票、骰子、百家乐或轮盘的结果 | [`draw-games/verifier/`](draw-games/verifier)：`draw-verify` |
| 使用德州扑克规则引擎或胜率计算 | [`engine/`](engine) |
| 求解翻后局面 | [`gto-solver/`](gto-solver) |
| 看牌桌 AI 怎么做决定 | [`holdem-bots/`](server-integration/holdem-bots/) · [`zjh-bots/`](server-integration/zjh-bots/) |
| 看其他游戏的服务端规则源码 | [`server-integration/`](server-integration/) |
| 让 AI 助手或编程代理读这个仓库 | [`llms.txt`](llms.txt) · [`AGENTS.md`](AGENTS.md) |

### 在线玩（免费网页版）

用手机或电脑浏览器免费玩，免下载，不涉及真钱。人机练习免注册，登录免费账号后可在公开桌入座或开好友房。是否有其他真人在桌以大厅为准，空位可能由 AI 补齐。

- **德州扑克网页版** · [免注册练习](https://app.bluffking.ai/games/poker?mode=bot&currency=practice&lang=zh) · [查看公开桌](https://app.bluffking.ai/lobby?game=poker&lang=zh) · [游戏介绍](https://bluffking.ai/zh/product/poker/)。可开 2–9 人好友桌，空位可由 AI 补齐。
- **炸金花（拼三张）网页版** · [免注册练习](https://app.bluffking.ai/games/zjh?mode=bot&currency=practice&lang=zh) · [查看公开桌](https://app.bluffking.ai/lobby?game=zjh&lang=zh) · [游戏介绍](https://bluffking.ai/zh/product/zjh/)。可开 2–10 人好友房。
- **牛牛（斗牛）网页版** · [免注册练习](https://app.bluffking.ai/games/niuniu?mode=bot&currency=practice&lang=zh) · [查看公开桌](https://app.bluffking.ai/lobby?game=niuniu&lang=zh) · [游戏介绍](https://bluffking.ai/zh/product/niuniu/)。可开 2–6 人抢庄牛牛好友房。

想找不涉及真钱的免费德州扑克练习网站：人机牌桌默认显示胜率与底池赔率提示，[胜率、补牌和底池赔率计算器](https://bluffking.ai/zh/tools/)不用登录。练习筹码和金豆没有现金价值，不能购买、充值或提现。与其他免费德州扑克网站的对比见[这篇文章](https://bluffking.ai/zh/blog/free-holdem-sites-no-real-money/)。

### 仓库内容

| Crate | 说明 |
|---|---|
| [`engine/`](engine) | 纯逻辑扑克引擎。`GameHand` 端到端打完一手牌(盲注 → 翻牌/转牌/河牌 → 边池 → 结算)。内含蒙特卡洛 **胜率(equity)** 估算与本地 **牌后求解器/教练**。无 IO、无 async、无数据库——同一套规则驱动实战与确定性回放。 |
| [`mental-poker/`](mental-poker) | 可验证发牌:默认德州方案(`pf2`,`pf-shuffle-v2`)——发牌前发牌方锁定一副逐张加密、可验证洗牌的标准牌并公布承诺,玩家种子决定公开的发牌顺序,亮出的牌用解密证明打开,未亮出的牌保持加密;另含**离线验证器** `pf_verify` 及其样例生成器 `pf_demo_hand`。另含真实的**服务端盲发**路径(重加密混洗、玩家持有的解密份额与多人门限恢复),驱动线上 *engine-blind* 牌桌(开源且可独立验证，另有历史跨厂商审计)。仅依赖 `engine` 的 `Card` 类型。 |
| [`mp-wasm/`](mp-wasm) | 对 `mental_poker::crypto_real`(真实服务端盲发路径)的 `wasm-bindgen` 封装,让浏览器本地运行可验证发牌。独立 crate,自带 workspace。 |
| [`gto-solver/`](gto-solver) | 封装开源 **AGPL-3.0** 的 `postflop-solver`(Discounted-CFR),隐藏在 BluffKing engine 类型之后(ADR-012);为免费公开的 `POST /api/tools/poker/solve` 学习工具提供支持。它的 AGPL 依赖是本仓库采用 AGPL 的原因。 |
| [`draw-games/verifier/`](draw-games/verifier) | 彩票、刮刮乐、骰宝、轮盘、鱼虾蟹及百家乐共用的确定性规则、房间签名证据链、本地随机种子验证和不联网的 `draw-verify` 命令行。自带工作区,由本版本后台代码直接引用。 |

### 反伙牌方法说明

[`docs/anti-collusion.zh.md`](docs/anti-collusion.zh.md)（[English](docs/anti-collusion.md)）说明线上牌桌如何发现伙牌、送筹码、多开账号和自动化打牌：用到的信号、统计方法、防误判措施、已知局限，以及公开研究和监管标准的参考清单。具体数值阈值不公开，检测器代码不在本仓库内。

### 彩票与骰宝开奖

[`draw-games/`](draw-games) 公开双色球、大乐透、TOTO、六合彩、快乐8、福彩3D、秒秒彩、刮刮乐、骰宝、鱼虾蟹和百家乐的开奖及发牌输入、抽样、奖级计算源码。号码彩票使用预先承诺的服务器种子和排序后的购买随机输入；刮刮乐及单人骰宝结合预先承诺的服务器种子与浏览器玩家种子。骰宝房间在下注前承诺服务器种子，封盘时签名有效投注名单（含全部下注者的种子），再用承诺种子与名单中下注者的种子计算骰点。签名接单凭证可核对本人的投注和种子在名单内。验证器无法区分运营方追加的种子与真人种子，需核对种子数与真人下注人数；运营方仍可拒收下注或作废一轮。轮盘好友房使用同一条签名证据链(`roulette-wager-v1`、`roulette-roster-v1`、`roulette-settled-v1`、`roulette-void-v1`),更早的未签名轮盘证明仍可验证。两种房间受理下注、锁定名单、开奖和结算的服务端源码见 [`server-integration/dealer-rooms/`](server-integration/dealer-rooms);这些文件引用闭源模块,属于源码公开,不能单独构建。鱼虾蟹与骰宝一样签名锁定名单并开骰。百家乐洗牌纳入入座玩家种子，停靴后可重算整靴。百家乐局后可核对已发牌是否符合下注前的牌靴承诺，服务器持有整靴。单人轮盘、老虎机、水果机、娃娃机和 2048 使用单人开奖验证协议。共用的 [`verifier/`](draw-games/verifier) 可以独立构建、离线重算证明。

定期开奖使用 `bluffking-lottery-local-v6-instant`。开奖后可从「我的彩票」下载证明，与购票回执核对。参见[线上发布清单](https://app.bluffking.ai/release-components.json)和[协议与离线验证说明](draw-games/index.html)。

```bash
cargo build --locked --manifest-path draw-games/verifier/Cargo.toml
./draw-games/verifier/target/debug/draw-verify proof.json --receipt pre-draw-receipt.json
```

### 为什么"可验证"发牌

可信的牌局应让玩家在牌后自行核对:发到的牌是否由 *开局前* 已承诺的输入推导而来
——而不是无条件信任运营方。`mental-poker` 的默认方案中,发牌方在开局前对一副逐张加密、
可验证洗牌的牌公布承诺,玩家种子决定公开的发牌顺序,亮出的牌用解密证明打开;任何人都能
对一手牌的验证包离线重跑验证器,确认发牌确由已承诺输入推导(防篡改 + 可复现)。更强的保证——服务器发出它自己都读不到的牌
(服务端盲发,保护该手未公开底牌的保密性)——是 `crypto_real` 路径——**已为 engine-blind 牌桌启用**(ADR-070),开源可复核，并有历史跨厂商审计记录。
把这部分开源正是重点:可被验证的公平,胜过让你信任的公平。

高级加密发牌以可信单一运营者为边界，并有交付与恢复限制；它不证明远端二进制，也不能排除运营方审查交付或操纵结算。见当前[信任边界](https://bluffking.ai/zh/blog/advanced-encrypted-dealing/)。

### 构建与核验

```bash
cargo build                              # engine + mental-poker + gto-solver(无需数据库/服务;仅首次拉取那一个固定的 git 依赖时联网)[U54]
cargo clippy --workspace -- -D warnings
cargo fmt --all -- --check
cargo deny check                         # 供应链门禁(漏洞 + 许可证)
```

离线验证器 `pf_verify` 是可运行的公平性核验:它核对一手德州的验证包(洗牌证明、
玩家种子、解密证明)并打印被证明的牌;`pf_demo_hand` 生成可直接喂给它的真实样例。
二者都无需数据库。各 crate 不带单元/集成测试套件;
上游项目只用一套针对运行中游戏的端到端测试来验证行为。

**跨厂商 AI 审计 + 如何自己核:** [`audits/cross-vendor-ai-audit.html`](audits/cross-vendor-ai-audit.html) —— 收录历史审查、现行隐私边界和默认发牌验证方式。

### 许可证 / 商标 / 第三方

- **BluffKing 代码：** AGPL-3.0-only，见 [`LICENSE`](LICENSE)。
- **品牌:** **BluffKing** 名称、logo 与视觉识别 **不** 随代码授权,见
  [`TRADEMARKS.md`](TRADEMARKS.md);fork 必须更名换标。
- **依赖:** 大部分为宽松许可(MIT / Apache-2.0 / BSD-3-Clause),有一个 copyleft
  例外——`gto-solver` crate 依赖 **AGPL-3.0** 的 `postflop-solver`(固定 commit),这
  正是本仓库采用 AGPL-3.0 的原因。见 [`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md)。

> 使用这些 crate 的线上服务是 **闭源** 的独立产品。项目所有者可对自有代码双重授权。
> [GTOpen 训练补丁](server-integration/holdem-bots/scripts/gtopen/) 随附 Apache-2.0 许可证。
> 对于 AGPL 覆盖的代码，按第 13 节，将修改版作为网络服务运行时须向用户提供对应源码。

### 贡献与安全

见 [`CONTRIBUTING.md`](CONTRIBUTING.md)(注意贡献者条款一节)与
[`SECURITY.md`](SECURITY.md)。
