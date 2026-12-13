# Zha Jin Hua bot strategy / 炸金花 AI 策略

This directory publishes the Rust decision code of BluffKing’s Zha Jin Hua
(炸金花, three-card poker) table bots and the self-play rig that measures it.

本目录公开 BluffKing 炸金花牌桌 AI 的 Rust 决策代码，以及衡量它的自对弈程序。

- [`bot.rs`](bot.rs) — every bot decision. A bot sees its own three cards
  (only after it looks) and the public betting log. It never reads another
  seat’s cards or the deck.
- [`zjh_selfplay.rs`](zjh_selfplay.rs) — plays the bots on the real hand
  engine ([`../zjh/hand.rs`](../zjh/hand.rs)) against a learning opponent or a
  scripted one and reports the opponent’s result in antes per hand.
- [`../holdem-bots/bot_adapt.rs`](../holdem-bots/bot_adapt.rs) — the online
  reads both games’ bots keep of each player’s betting lines.

- [`bot.rs`](bot.rs)：AI 的全部决策。它只看自己的三张牌（看牌之后）和公开的下注记录，
  不读取其他座位的牌，也不读取牌堆。
- [`zjh_selfplay.rs`](zjh_selfplay.rs)：在真实牌局引擎上让 AI 对战一个会学习的对手
  或固定打法的对手，输出对手每手的输赢（以底注计）。
- [`../holdem-bots/bot_adapt.rs`](../holdem-bots/bot_adapt.rs)：两款游戏的 AI
  共用的在线读牌，记录每位玩家各条下注线路的结果。

## How a bot decides / 决策方法

1. **Ranges, not single hands.** Each opponent is given a range over the
   strength ranking from what it has shown: blind (any three cards), looked,
   called at the looked price once or several times, raised after looking, won
   a compare. A range has a floor and a share of weaker hands below it
   (bluffs and loose calls).
2. **Ranges come from real play.** The floors and bluff shares are measured
   from finished hands on the hosted tables, where every seat’s cards are in
   the record. The table of measurements is in the comment on `HUMAN_RAISE`.
   Two findings drive most of it: the size of a looked raise did not follow
   the strength of the hand, and a looked caller’s range tightens with every
   call.
3. **Equity against those ranges.** The bot’s chance to win is the share of
   each opponent’s range it beats under the room’s rules (235 beats 豹子, a
   tied compare loses for the initiator, wild cards and 五选三 included), with
   its own cards removed from the deck.
4. **Price.** It continues when that chance pays for the call plus a charge
   for the rounds still to come.
5. **Blind or look.** Looking is free but doubles every later price. A blind
   bot compares what a blind call is worth with what looking first is worth
   (pay the looked price with the hands that can, fold the rest) and looks
   when that is more. Against blind opponents alone that means a pot under
   twice the bet; against a looked player credited with a strong range,
   almost always.
6. **Raises.** Strong hands raise, and the best ask for the most. Without a
   strong hand, heads-up, it raises when the opponent’s expected folds make
   the raise worth more than calling or folding, at the same sizes it uses
   for value.
7. **Reads of each player.** How often a player raises after looking, how
   often it keeps a looked hand, and how each of its betting lines has ended
   against the bots move that player’s ranges within a few hands. A player
   who only bets strong hands is paid less; one who bluffs is called more.

1. **按范围而不是单手牌判断。** 根据对手公开做过的事（闷牌、看牌、按看牌价跟过几次、
   看牌后加注、比牌获胜）给出它在牌力排名上的范围：一个下限，加上下限以下的一部分弱牌
   （诈唬和松跟）。
2. **范围来自真实牌局。** 下限和诈唬比例是从线上已结束牌局统计出来的（牌局记录里有
   每个座位的牌），数据表在 `HUMAN_RAISE` 的注释里。最关键的两点：看牌后加注的大小
   和牌力无关；看牌后每多跟一次，范围就更紧。
3. **对范围算胜率。** 按房间规则（235 吃豹子、比牌平局发起方输、赖子和五选三都算在内），
   去掉自己的三张牌后，计算能赢对手范围里多少手牌。
4. **价格。** 胜率够付这次跟注和之后几轮的预计花费才继续。
5. **闷还是看。** 看牌免费，但之后每次下注都要付看牌倍率。闷牌的 AI 比较「继续闷跟」
   和「先看牌」（能跟的牌按看牌价跟，其余弃掉）各值多少，看牌更值才看。对手都在闷时，
   只有底池不到注额两倍才看；桌上有看过牌、范围很强的玩家时几乎都会看。
6. **加注。** 强牌加注，最强的牌加得最多。没有强牌、单挑时，如果对手预期的弃牌让加注
   比跟注和弃牌都划算，就用和价值加注相同的大小加注。
7. **对每位玩家的读牌。** 一位玩家看牌后加注的频率、看牌后留牌的频率、每条下注线路
   对 AI 的结果，会在几手之内改变 AI 对它的范围判断：只在强牌时下注的玩家拿到的跟注
   变少，诈唬的玩家被跟得更多。

Every bot plays this one strategy. Where it mixes (how often a strong hand
raises, how often it compares), a bolder or steadier mood is drawn per hand, so
the table is not predictable seat by seat.

所有 AI 用同一套策略。需要混合的地方（强牌多常加注、多常比牌）每手随机取偏激进或
偏稳健的一档，所以无法按座位预测。

## Measuring it / 如何衡量

```text
cargo run -p server --example zjh_selfplay -- --seats 6 --rounds 3 --train 4000000 --eval 400000
cargo run -p server --example zjh_selfplay -- --player population --train 0 --eval 300000
```

The first command trains a Q-learning opponent against the bots, including
their online reads, and prints its final result and the lines it settled on.
That result is a lower bound on what a player can win from the bots at that
table size. `--player` also takes `station`, `pair-or-fold`,
`blind-raise:<antes>` and `population` (a player that keeps and raises looked
hands at the measured rates).

第一条命令训练一个 Q-learning 对手去打 AI（含在线读牌），输出它最终每手的输赢和
它选定的打法，这是该桌型下玩家能从 AI 身上赢到的下限。`--player` 还可以选
`station`（跟注站）、`pair-or-fold`（有对子才打）、`blind-raise:<底注倍数>`（闷加）
和 `population`（按实测比例留牌和加注的玩家）。

The source is copied unchanged from the server revision identified by the
mirror tag. It references the hosted room, session and runtime modules and is
provided for source review. Player records and the reads accumulated online
are held by the hosted service. The dealer is in
[`../zjh/fairness.rs`](../zjh/fairness.rs).

镜像标签对应的服务端版本会原样同步这些源码。它依赖托管服务的房间、会话和运行时模块，
可直接阅读审查。玩家记录和线上累积的读牌保存在托管服务。发牌实现见
[`../zjh/fairness.rs`](../zjh/fairness.rs)。
