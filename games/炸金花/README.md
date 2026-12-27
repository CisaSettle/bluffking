# 炸金花网页版：免费在线玩，源码公开

[English](../zha-jin-hua/) · [全部游戏](../) · [仓库首页](../../)

BluffKing 炸金花（拼三张、扎金花）在手机或电脑浏览器里直接玩，不用下载。本页列出这款游戏在本仓库里的全部源码：规则、牌局状态机、发牌证明和牌桌 AI。

## 在线玩

- [免注册和 AI 练习炸金花](https://app.bluffking.ai/games/zjh?mode=bot&currency=practice&lang=zh)：练习闷牌、看牌和比牌。
- [查看炸金花公开桌](https://app.bluffking.ai/lobby?game=zjh&lang=zh)。登录免费账号后可入座。是否有其他真人在桌以大厅为准，空位可能由 AI 补齐。
- [规则和好友房说明](https://bluffking.ai/zh/product/zjh/)。登录后可开 2–10 人好友房。

牌型大小：豹子 > 顺金 > 金花 > 顺子 > 对子 > 散牌。

所有牌桌只用虚拟筹码。练习筹码和金豆没有现金价值，不能购买、充值或提现。

## 源码在哪

| 想找什么 | 位置 |
|---|---|
| 牌型与比牌规则 | [`zjh/rules.rs`](../../server-integration/zjh/rules.rs) |
| 牌局状态机：闷牌、看牌、跟注、加注、比牌、全押 | [`zjh/hand.rs`](../../server-integration/zjh/hand.rs) |
| 发牌：锁定牌堆、承诺、玩家种子交换、证明 | [`zjh/fairness.rs`](../../server-integration/zjh/fairness.rs) · [`pf_dealing.rs`](../../server-integration/pf_dealing.rs) |
| 大小王房间的牌堆证明 | [`card_proofs.rs`](../../server-integration/card_proofs.rs) · [`mental-poker/src/card_proof.rs`](../../mental-poker/src/card_proof.rs) |
| 发牌证明的格式与核验 | [`mental-poker/src/pf2_zjh.rs`](../../mental-poker/src/pf2_zjh.rs) · [`pf_verify`](../../mental-poker/src/bin/pf_verify.rs) |
| 牌桌 AI 的决策代码和自对弈测量 | [`zjh-bots/`](../../server-integration/zjh-bots) |

`server-integration/` 里的文件是原样公开的服务端源码，供阅读核对，不能单独编译。房间运行、钱包和账本代码不公开。

## 自己核验一手牌

炸金花沿用德州扑克的加密牌堆证明：每个座位取连续三张，游戏、牌局和座位名单一起写入牌堆上下文。发牌进程知道牌面；证明说明的是这手牌确实来自开局前锁定的那副牌。

```bash
cargo run -p mental-poker --bin pf_verify -- --hand bundle.json
```
