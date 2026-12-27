# 牛牛（斗牛）网页版：免费在线玩，源码公开

[English](../niu-niu/) · [全部游戏](../) · [仓库首页](../../)

BluffKing 牛牛（斗牛、抢庄牛牛）在手机或电脑浏览器里直接玩，不用下载。本页列出这款游戏在本仓库里的全部源码：规则、牌局状态机和发牌证明。

## 在线玩

- [免注册和 AI 练习牛牛](https://app.bluffking.ai/games/niuniu?mode=bot&currency=practice&lang=zh)：每人五张牌，三张凑成 10 的倍数，剩下两张算牛几。
- [查看牛牛公开桌](https://app.bluffking.ai/lobby?game=niuniu&lang=zh)。登录免费账号后可入座。是否有其他真人在桌以大厅为准，空位可能由 AI 补齐。
- [规则和好友房说明](https://bluffking.ai/zh/product/niuniu/)。登录后可开 2–6 人抢庄牛牛好友房。

所有牌桌只用虚拟筹码。练习筹码和金豆没有现金价值，不能购买、充值或提现。

## 源码在哪

| 想找什么 | 位置 |
|---|---|
| 牌型和牛几计算 | [`niuniu/rules.rs`](../../server-integration/game-rules/niuniu/rules.rs) |
| 牌局状态机：抢庄、下注、亮牌、结算 | [`niuniu/hand.rs`](../../server-integration/game-rules/niuniu/hand.rs) |
| 发牌位置与证明（含纯数字房间） | [`niuniu/fairness.rs`](../../server-integration/game-rules/niuniu/fairness.rs) |
| 发牌记录的离线核验 | [`mental-poker/src/niuniu_transcript.rs`](../../mental-poker/src/niuniu_transcript.rs) · [`pf_verify`](../../mental-poker/src/bin/pf_verify.rs) |
| 三公、捞腌菜等庄家类玩法共用的规则 | [`game-rules/banker/`](../../server-integration/game-rules/banker) |

`server-integration/` 里的文件是原样公开的服务端源码，供阅读核对，不能单独编译。房间运行、钱包和账本代码不公开。

## 自己核验一手牌

牛牛沿用德州扑克的洗牌证明和解密证明：按座位从小到大，每个座位取连续五张。纯数字房间用同一副 52 张牌按顺序发，跳过 10 和 J、Q、K，证明会打开到最后一张已发牌为止的每个位置，所以能看到被跳过的确实是 10 和花牌。只有已结束的牌局可以打开。

```bash
cargo run -p mental-poker --bin pf_verify -- --hand bundle.json
```
