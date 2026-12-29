# 彩票与骰宝：公开过程，独立复核

[中文 / English：完整说明与语言切换](index.html)

本目录公开双色球、大乐透、TOTO、六合彩、快乐8、福彩3D、秒秒彩、刮刮乐、骰宝、鱼虾蟹、百家乐和轮盘的开奖、发牌和中奖计算源码，并提供独立离线验证器。采用仓库根目录的 [AGPL-3.0-only 许可证](../LICENSE)，公开内容由上游逐文件同步。

## 本地复算 · Reproduce a draw offline

[十种玩法的开奖结果样例](verifier/examples/results/)完全使用模拟数据。示例私钥只为演示签名生成，不代表运营方。将 `yuxiaxie` 换成 `baccarat`、`marbles`、`ssq`、`dlt`、`toto`、`marksix`、`happy8`、`fucai3d` 或 `miaomiao` 可以复算其他玩法。

[Browse ten synthetic results](verifier/examples/results/) or generate a synthetic result and verify it offline from the repository root. The example signing key is public and has no connection to the operator. Replace `yuxiaxie` with any game identifier above.

```sh
cd draw-games/verifier
cargo run --locked --example local_draws -- yuxiaxie > proof.json
cargo run --locked --bin draw-verify -- proof.json
cd ../..
```

For a real draw, use the proof downloaded after settlement and the receipt saved in advance. The [example source](verifier/examples/local_draws.rs) uses exactly the same deterministic rules. No player history or live secrets are in this repository.

号码彩票在购票前公布服务器种子承诺，每次购买用请求的随机 UUID 派生一个输入。开奖时合并排序去重后的输入和服务器种子。选号、投注金额、时间戳不参与抽号。刮刮乐与单人骰宝使用预先承诺的服务器种子和浏览器玩家种子。骰宝房间持久化签名接单凭证；封盘时签名有效投注名单（接单凭证的加盐哈希及全部下注者的种子，排序），随即开骰。骰点只取决于已承诺的服务端种子和名单中全部下注者的种子（锁定时间、凭证盐值等运营方签入的字段不参与开骰），不使用 drand。本人签名接单凭证可与名单中的哈希核对，名单不披露姓名或投注金额。最后一颗种子到达后服务器即知结果，仍可拒收下注或作废本轮；验证器无法区分运营方追加的种子与真人种子，需核对种子数与真人下注人数一致。骰宝金豆大奖可用投注种子和专属证明复算。

轮盘好友房与骰宝房间使用同一条签名证据链：每轮先承诺服务器种子，签名接单凭证持久化后推送给玩家，封盘时签名有效投注名单，随即用承诺种子和名单中全部下注者的种子开出号码，并签名结算或作废。更早的未签名轮盘证明仍可验证。两种房间受理下注、锁定名单和结算的服务端源码见 [server-integration/dealer-rooms/](../server-integration/dealer-rooms/)。

鱼虾蟹采用与骰宝相同的签名接单、锁定名单与开骰流程。协议为 `yuxiaxie-room-v2`，本人接单记录可用 `GET /api/history/yuxiaxie-round-proof?round_id=UUID` 找回。百家乐先公布服务器种子承诺，再结合入座玩家的种子洗牌。牌靴停用后可离线复算整靴。

百家乐押注前公布每靴的 Merkle 根和本轮起始位置。局后提供已发牌的索引、盐值和 Merkle 路径，离线验证器依此核对牌面、补牌与胜负。服务器持有整靴，验证材料只打开本局已发牌。投注者可从本人的历史下载包含已结算投注的版本，比较下注前保存的投注条件并复算派彩。

单人轮盘、老虎机、水果机、弹珠机、娃娃机和 2048 共用 [单人开奖验证协议](verifier/src/solo.rs)。服务器首先发出绑定局号的种子承诺，浏览器保存该承诺、玩家种子和下注／操作输入后再提交。服务器只受理该承诺一次，受理后的同一请求恢复同一结果。证明揭示后可复算轮盘号码和返还、老虎机每次落下的符号、连爆、免费旋转和返还、水果机跑灯与比倍、弹珠机每颗弹珠的路线和返还、娃娃机抓取与大奖，以及 2048 初始随机种子。领取 2048 返还后，导出文件还包括操作和显示的返还。离线验证器按同一套规则重放并核对返还金额。运营方仍可拒绝受理或中止请求。

同一协议也覆盖 Call / Fold 与幸运抽奖的金豆奖励。幸运抽奖的候选名单留在设备上，提交内容只有名单哈希和人数；验证器可复算获选位置。选择导出私密证明会附上名单和随机盐，能核对实际获选姓名，请勿公开分享私密证明。

[verifier/](verifier) 是后台代码与离线验证器共用的可独立构建规则库。从公开仓库根目录运行：

```sh
cargo build --locked --manifest-path draw-games/verifier/Cargo.toml
./draw-games/verifier/target/debug/draw-verify proof.json --receipt pre-draw-receipt.json
```

骰宝和轮盘房间的签名文件可用 `draw-verify proof.json --evidence-key TRUSTED_KEY_HEX` 核对。请先从 `GET /api/history/draw-evidence-key` 取得并保存运营方 Ed25519 公钥。下注人登录后可用 `GET /api/history/sicbo-round-proof?round_id=UUID` 找回本人最新的 `acceptance`、签名名单及结算或作废的 `proof`，也可加 `revision=N` 取指定的历史修订；轮盘好友房对应 `GET /api/history/roulette-round-proof?round_id=UUID`。接单和名单分别封装为 `{"kind":"sicbo-wager-v1","acceptance":…}` 或 `{"kind":"sicbo-roster-v1","roster":…}` 交给命令行，轮盘为 `roulette-wager-v1` 和 `roulette-roster-v1`。可用 `--receipt sicbo-wager-acceptance.json` 将本人签名凭证与名单或结算证明核对。签名中的接单和锁定时间由运营方记录，没有外部时间戳。2026-11-28 起按 drand Quicknet 信标结算的旧轮次仍可验证。

浏览器导出的 `{proof, receipt}` 文件可直接作为唯一参数。没有开奖前回执时仍能重算，但不能声称已与先前看到的承诺核对。验证器不联网，也不证明实际钱包入账、发布时间或部署身份。

完整协议、无需服务器的定期开奖重算、保存期限与源码导航见 [index.html](index.html)，默认中文，可切换 English。

A `board-replay-v1` document from a completed Gomoku, Xiangqi, or Chinese Checkers match can be checked with the same command. The verifier replays the public moves with the production rule code and compares the final board and rule-derived result. For endings based on a recorded event such as a timeout or draw agreement, the verification result identifies the supplied event as reported and confirms only the board, moves, and their consistency with it.
