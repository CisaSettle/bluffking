# mental-poker

[中文](#中文) · [Repository home](../) · [Game index](../games/)

Verifiable card dealing. Pure Rust with no async, no IO and no database; `unsafe` is forbidden. The server, the browser client ([`mp-wasm`](../mp-wasm)) and the offline verifier all use this crate.

## Two dealing paths

| Path | Where it runs | What a player can check | Modules |
|---|---|---|---|
| Default dealing | Texas Hold'em, Zha Jin Hua, Niu Niu and the other card and mahjong games | The dealer locked an encrypted, shuffled standard deck before the hand; shown cards open with decryption proofs. The dealer process knows the cards. | [`pf2.rs`](src/pf2.rs) · [`pf2_zjh.rs`](src/pf2_zjh.rs) · [`niuniu_transcript.rs`](src/niuniu_transcript.rs) · [`card_proof.rs`](src/card_proof.rs) |
| Advanced encrypted dealing | Opt-in Hold'em tables where every seat is a human | Players hold decryption shares, so the server does not hold unshown hole cards in the clear during the hand. One trusted operator is still assumed. | [`crypto_real/`](src/crypto_real) · [`blind_transcript.rs`](src/blind_transcript.rs) |

The limits of the second path are in the [trust boundary](https://bluffking.ai/en/blog/advanced-encrypted-dealing/) and the [audit notes](../audits/cross-vendor-ai-audit.html).

## Layout

| File | What it owns |
|---|---|
| [`src/pf2.rs`](src/pf2.rs) | Hold'em dealing bundle: locked deck, shuffle proof, player seeds, decryption proofs |
| [`src/pf2_zjh.rs`](src/pf2_zjh.rs) | Zha Jin Hua adapter: three cards per seat, up to ten seats |
| [`src/niuniu_transcript.rs`](src/niuniu_transcript.rs) | Niu Niu transcript verification |
| [`src/card_proof.rs`](src/card_proof.rs) | Game-independent encrypted decks and selective openings |
| [`src/crypto_real/`](src/crypto_real) | Key generation (`dkg.rs`), re-encryption shuffle (`shuffle.rs`), threshold decryption (`decrypt.rs`), recovery, Ed25519 signing |
| [`src/bin/pf_verify.rs`](src/bin/pf_verify.rs) | Offline verifier for all of the above |
| [`src/bin/pf_demo_hand.rs`](src/bin/pf_demo_hand.rs) | Emits a real, verifiable Hold'em fixture |

## Verify

```bash
cargo run -p mental-poker --bin pf_demo_hand | cargo run -p mental-poker --bin pf_verify -- -
cargo run -p mental-poker --bin pf_verify -- --hand bundle.json
```

Exit code 0 means the bundle verified, 1 means verification failed and 2 means a usage, IO or parse error. `--party-fingerprint <64-hex>` matches an encrypted-deal transcript against a fingerprint you recorded yourself.

---
<a id="中文"></a>

## 中文

[仓库首页](../) · [游戏索引](../games/)

可验证发牌。纯 Rust，无异步、无 IO、无数据库，禁用 `unsafe`。服务端、浏览器端（[`mp-wasm`](../mp-wasm)）和离线验证器共用这个 crate。

| 发牌方式 | 用在哪 | 玩家能核对什么 | 模块 |
|---|---|---|---|
| 默认发牌 | 德州扑克、炸金花、牛牛及其余牌类和麻将 | 发牌方在开局前锁定了一副加密并洗好的标准牌，亮出的牌附带解密证明。发牌进程知道牌面。 | [`pf2.rs`](src/pf2.rs) · [`pf2_zjh.rs`](src/pf2_zjh.rs) · [`niuniu_transcript.rs`](src/niuniu_transcript.rs) · [`card_proof.rs`](src/card_proof.rs) |
| 进阶加密发牌 | 全真人的德州牌桌自选 | 解密份额由玩家持有，本手牌进行中服务器不以明文持有未亮出的底牌。仍需信任单一运营方。 | [`crypto_real/`](src/crypto_real) · [`blind_transcript.rs`](src/blind_transcript.rs) |

第二种方式的限制见[信任边界说明](https://bluffking.ai/zh/blog/advanced-encrypted-dealing/)和[审计说明](../audits/cross-vendor-ai-audit.html)。各文件的内容见上方 Layout，核验命令见上方 Verify：退出码 0 表示证明通过，1 表示核验失败，2 表示用法、读写或解析错误。
