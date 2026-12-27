# 德州扑克网页版：免费在线玩，源码公开

[English](../texas-holdem/) · [全部游戏](../) · [仓库首页](../../)

BluffKing 德州扑克在手机或电脑浏览器里直接玩，不用下载。本页列出这款游戏在本仓库里的全部源码：规则引擎、发牌与发牌证明、牌桌 AI 和求解器。

## 在线玩

- [免注册和 AI 练习德州扑克](https://app.bluffking.ai/games/poker?mode=bot&currency=practice&lang=zh)：可选 1–8 个 AI 对手，人机牌桌默认显示胜率与底池赔率提示，打完可逐手复盘。
- 预选练习桌（含本人） · [2 座单挑](https://app.bluffking.ai/games/poker?lang=zh&mode=bot&currency=practice&seats=2) · [6 座](https://app.bluffking.ai/games/poker?lang=zh&mode=bot&currency=practice&seats=6) · [9 座](https://app.bluffking.ai/games/poker?lang=zh&mode=bot&currency=practice&seats=9)
- [查看德州扑克公开桌](https://app.bluffking.ai/lobby?game=poker&lang=zh)。登录免费账号后可入座。是否有其他真人在桌以大厅为准，空位可能由 AI 补齐。
- [规则和好友房说明](https://bluffking.ai/zh/product/poker/)。登录后可开 2–9 人好友桌，可让 AI 补齐空位。
- [胜率、补牌和底池赔率计算器](https://bluffking.ai/zh/tools/)：不用登录。

所有牌桌只用虚拟筹码。练习筹码和金豆没有现金价值，不能购买、充值或提现。

## 源码在哪

| 想找什么 | 位置 |
|---|---|
| 一手牌的完整规则：盲注、下注轮、边池、摊牌 | [`engine/src/game/`](../../engine/src/game) · [`round.rs`](../../engine/src/round.rs) · [`betting.rs`](../../engine/src/betting.rs) |
| 牌型比较 | [`engine/src/eval.rs`](../../engine/src/eval.rs) |
| 短牌德州 | [`engine/src/shortdeck.rs`](../../engine/src/shortdeck.rs) · [`game-rules/shortdeck/`](../../server-integration/game-rules/shortdeck) |
| 胜率计算、补牌、翻前范围、局后建议 | [`engine/src/solver/`](../../engine/src/solver) |
| 翻后求解器（Discounted-CFR） | [`gto-solver/`](../../gto-solver) · 接口源码 [`gto_solve.rs`](../../server-integration/gto_solve.rs) |
| 默认发牌：密封发牌进程 | [`sealed_dealer.rs`](../../server-integration/sealed_dealer.rs) · [`pf_dealing.rs`](../../server-integration/pf_dealing.rs) |
| 发牌证明的格式与核验 | [`mental-poker/src/pf2.rs`](../../mental-poker/src/pf2.rs) · [`pf_verify`](../../mental-poker/src/bin/pf_verify.rs) |
| 进阶加密发牌（全真人牌桌自选） | [`mental-poker/src/crypto_real/`](../../mental-poker/src/crypto_real) · 浏览器端 [`mp-wasm/`](../../mp-wasm) |
| 牌桌 AI 的决策代码和策略数据 | [`holdem-bots/`](../../server-integration/holdem-bots) |
| 反伙牌方法说明 | [`docs/anti-collusion.zh.md`](../../docs/anti-collusion.zh.md) |

## 自己核验一手牌

默认发牌下，发牌方在开局前锁定一副加密并洗好的标准牌并作出承诺，玩家种子决定公开顺序，亮出的牌附带解密证明，未亮出的牌保持加密。发牌进程知道牌面；证明说明的是这手牌确实来自开局前锁定的那副牌。

```bash
# 生成一手演示牌并离线核验
cargo run -p mental-poker --bin pf_demo_hand | cargo run -p mental-poker --bin pf_verify -- -
# 核验保存下来的证明文件
cargo run -p mental-poker --bin pf_verify -- --hand bundle.json
```

进阶加密发牌的适用范围和限制见[信任边界说明](https://bluffking.ai/zh/blog/advanced-encrypted-dealing/)和[审计说明](../../audits/cross-vendor-ai-audit.html)。
