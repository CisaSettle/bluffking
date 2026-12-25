# gto-solver

[中文](#中文) · [Repository home](../) · [Texas Hold'em guide](../games/texas-holdem/)

Postflop solver for heads-up Texas Hold'em. A safe wrapper over the open-source AGPL-3.0 [`postflop-solver`](https://github.com/b-inary/postflop-solver) (Discounted-CFR over the unabstracted two-player postflop tree) that takes and returns only BluffKing `engine` types. It powers the free study tool at `POST /api/tools/poker/solve`; the endpoint source is [`server-integration/gto_solve.rs`](../server-integration/gto_solve.rs).

## What a solve means

The result is an approximate Nash equilibrium for the inputs given: the two ranges, the bet-size set and the stopping point. `SolveOutput` reports all three together with the measured exploitability, so a caller can show them next to the strategy.

## Layout

| File | What it owns |
|---|---|
| [`src/lib.rs`](src/lib.rs) | `SolveRequest`, `validate_request`, `solve_spot_with`, `SolveOutput`, `SolveLimits` (memory guard), `SolveControl` (deadline and cancel) |
| [`src/policy.rs`](src/policy.rs) | Frozen, queryable two-player postflop continuation policies |
| [`src/river/`](src/river) | Bounded multiway river solving: tree, CFR and exploit search |
| [`examples/river_solve.rs`](examples/river_solve.rs) | Offline river solving from a JSON job on stdin |

## Build

```bash
cargo build -p gto-solver
cargo run -p gto-solver --example river_solve < job.json
```

Inputs are validated before a game tree is built, and a solve whose estimated memory exceeds `SolveLimits::max_memory_bytes` is rejected without allocating. The upstream crate uses `unsafe` and SIMD, so run a solve on a blocking thread.

## License

AGPL-3.0-only. This crate's AGPL dependency is why the whole repository is AGPL-3.0; see [`THIRD-PARTY-NOTICES.md`](../THIRD-PARTY-NOTICES.md).

---
<a id="中文"></a>

## 中文

[仓库首页](../) · [德州扑克说明](../games/德州扑克/)

德州扑克单挑翻后求解器。它封装开源的 AGPL-3.0 [`postflop-solver`](https://github.com/b-inary/postflop-solver)（在不做抽象的两人翻后博弈树上运行 Discounted-CFR），对外只使用 BluffKing `engine` 的类型。免费学习工具 `POST /api/tools/poker/solve` 用的就是它，接口源码在 [`server-integration/gto_solve.rs`](../server-integration/gto_solve.rs)。

**结果的含义**：求解结果是给定输入下的近似纳什均衡，输入包括双方范围、下注尺度集合和停止条件。`SolveOutput` 会同时给出这三项和实测的可剥削度。

| 文件 | 内容 |
|---|---|
| [`src/lib.rs`](src/lib.rs) | `SolveRequest`、`validate_request`、`solve_spot_with`、`SolveOutput`、`SolveLimits`（内存上限）、`SolveControl`（时限与取消） |
| [`src/policy.rs`](src/policy.rs) | 冻结的、可查询的两人翻后续行策略 |
| [`src/river/`](src/river) | 有界的多人河牌求解：博弈树、CFR 和剥削搜索 |
| [`examples/river_solve.rs`](examples/river_solve.rs) | 从标准输入读取 JSON 任务的离线河牌求解 |

构建命令见上方 Build。输入会先校验再建树，预计内存超过 `SolveLimits::max_memory_bytes` 的求解会直接拒绝。
