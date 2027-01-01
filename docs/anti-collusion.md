# Anti-collusion methodology

English · [中文](anti-collusion.zh.md)

This document describes how BluffKing looks for collusion, chip dumping, multi-accounting and automated play at its card tables, and what the public literature offers on the same problem. It is a description of method. The detector source is not part of this repository.

**What is deliberately left out.** Signals, statistical method and safeguards are described here. Numeric thresholds, sample minimums, window sizes, suppression timings and detector-specific coverage gaps are withheld, so that this document cannot be used as a tuning guide for evasion. Where a number would be needed to reproduce a detector, the text says "a minimum sample" or "a conservative threshold" instead.

**Context.** BluffKing is a no-real-money game center. Gold beans and practice chips have no cash value and cannot be bought, topped up, withdrawn or cashed out. Collusion still matters: it spoils the game for the third player at the table, distorts leaderboards and tournaments, and is the usual route for farming free beans across throwaway accounts.

## 1. Threat taxonomy

| Threat | What it is | How it shows up in hand records |
|---|---|---|
| Collusion / team play | Two or more players share hole cards or agree on a joint strategy against the rest of the table. | Decisions against one specific opponent differ sharply from the same player's decisions against everyone else in comparable spots; the pair rarely contests a pot to showdown. |
| Soft play | Declining to bet or raise against a partner. | Unusually high fold, check-back or skipped-bet rates against one opponent only. |
| Chip dumping | Deliberately losing chips to a partner. | Repeated one-directional transfers: all-ins lost to one opponent far above the player's own record, large bets followed by an unforced fold, or folds when there was nothing to call. |
| Whipsaw / squeeze | Partners raise and re-raise around a third player to push that player out. | A bettor, a caller in between, a raise and a re-raise; the caller folds and then one partner immediately folds cheaply to the other. Repeats in both directions. |
| Ghosting | A second person advises the seated player in real time. | Mostly invisible in a single account's record; visible only through assistance requests or decision quality that does not match history. |
| Multi-accounting | One person operates several accounts, at the same table or in the same tournament. | Shared network address, shared browser installation, nearby device locations, and decision times that move together across two seats. |
| Bots / real-time assistance (RTA) | Software plays or advises. | Decision timing that is too regular across varied situations; in combination, unusually close agreement with a solver reference. |
| Bean-transfer farming | Fresh accounts collect free beans and move them to one account, by gift or by losing on purpose. | Gift fan-in from new accounts with no play; heads-up tables where one side loses repeatedly with give-away actions; referral clusters on disposable email domains. |

## 2. Design principles

1. **Asynchronous only.** No detector sits in the path of a player action, a settlement or a wallet write. A settled hand posts a hint to a background queue and returns. Analysis runs on separate workers and separate database connections.
2. **Bounded queues that drop under pressure.** Every queue has a fixed size. When it is full the hint is dropped, and a periodic scan or the nightly sweep picks the table up later. A table already waiting is not queued twice, so a busy table cannot crowd out the others.
3. **Review leads, not verdicts.** Behavioural detectors for Hold'em, Zha Jin Hua (炸金花) and Niu Niu (牛牛) write a review lead for staff. They do not change balances or restrict accounts. Automatic account action exists only in the bean-farming guard (section 4.7), under narrow, corroborated conditions.
4. **Action evidence is required. Losing a lot is not dumping.** A weak player loses the same way a dumper does. A result pattern alone never punishes an account; a lead needs the decisions themselves to be abnormal.
5. **Own-baseline, directed comparison.** The question is never "does this player fold a lot?" but "does this player fold to *this* opponent far more than to others in matched situations?" Each player is their own control. Comparisons are directed (A towards B is measured separately from B towards A) and stratified by context: stakes, table size, position, stack depth, bet pressure, and tournament stage where relevant.
6. **Conservative nulls and minimum samples.** A lead needs a minimum number of decisions against the suspect opponent, a minimum against several other opponents, a large gap between the two rates, and separated confidence intervals (Wilson score intervals; binomial tail tests for streaks). If the baseline is missing, the result is "no conclusion", not "suspicious".
7. **Validated input.** A hand enters analysis only when its action sequence is continuous, stacks are conserved and participants are unique. Timeouts and forced actions are not counted as choices. Missing timing data cannot produce timing evidence.
8. **Bots are excluded from pair statistics.** House bots never form half of a suspect pair and never serve as a human baseline.
9. **Public table notices.** When a new lead is raised and the players are still seated, the table chat and scrolling banner name the seats under review and the kind of signal. Evidence, thresholds, network addresses and hand lists stay with staff. The help pages and privacy policy disclose this.
10. **Dedupe and dismissal suppression.** The same pair, signal type and detector raise one case, not one per hand. A case that staff dismissed suppresses the same lead for a cooling-off period.
11. **Append-only review history.** Each staff decision records actor, time, previous and new state and a note. Dismissal and escalation require a reason. Edits are checked against the case revision so two reviewers cannot overwrite each other.
12. **Data minimisation.** Plaintext network addresses live only in memory for the lifetime of the connection; stored evidence carries at most a keyed hash. Device locations are voluntary outside tournaments and coordinates are never shown in chat or stored in a case.

## 3. How detection is scheduled

Three layers cover the same tables at different speeds:

- **Near-real-time.** Each settled hand with two or more human players queues its table, whether or not bots are also seated. A single worker analyses one table at a time, rate-limited per table, so a lead can reach the table while the players are still there.
- **Periodic scan.** A background loop re-checks live tables for shared addresses, nearby locations and per-table behaviour. It covers anything the real-time queue dropped.
- **Nightly historical sweep.** In a fixed off-peak window, every recent tournament participant and every account with recent hands against at least one other human is checked against a capped window of that account's own history. This is where cross-table patterns are found. The sweep pauses while two or more humans are playing at a table (a single human among bots does not pause it), stops at a hard deadline, alerts staff, naming the tables that held it, when it has been kept from running several nights in a row, reuses unchanged results, and reports its coverage to staff. A completed sweep is not proof that every account is clean.

## 4. Detector families

### 4.1 Texas Hold'em (regular tables)

- **Directed soft play.** Voluntary folds against one opponent compared with the same player's folds against others at the same street and bet pressure.
- **Opponent-specific preflop and flop decisions.** Fold to a re-raise, fold to a squeeze, and skipped continuation bets, measured per opponent and matched on position, table size, stakes, effective stack depth and price.
- **Matched opponent profile.** A broader set of opportunity-and-outcome statistics in the style of hand-tracking software (voluntary entry, raises, steals and defence, re-raises, street-by-street aggression, showdown and non-showdown outcomes), each conditioned on the opponent and compared within matched strata. The strongest contrast is the lead; the others are supporting context for the reviewer.
- **Better hand folded to one opponent.** In pots with three or more seats, a manual postflop fold facing one human's bet while the folder's made hand beat the bettor's and the price was clearly good, judged on the dealt cards. A lead needs repeated folds of this kind toward the same opponent, a minimum amount moved, and significance against two baselines: the folder's own matched decisions against other human bettors, and how other players fold to that same bettor (so a frequent bluffer does not make everyone who folds to them look suspicious). Cards are read only for pairs that already pass a card-free count gate.
- **River check-back.** Checking behind on the river when last to act, against one opponent versus others.
- **One-way all-in transfers.** Repeated heads-up all-in losses to one opponent, compared with the player's all-in record against others.
- **Whipsaw.** The raise-around-a-caller pattern from section 1, counted once per hand, required in both directions and against more than one distinct caller. The caller is never part of the suspect pair.
- **Timing correlation.** Correlated voluntary decision times between two seats, above both players' correlation with every other tablemate. Measured per table only, because table tempo shifts create spurious correlation across tables.
- **Cross-table network.** A player linked by the whipsaw pattern to more than one partner across more than one table is reported as a group, with a hub and edges. Sitting together or calling alone never creates a link.
- **Regular groups.** Accounts that attend public tables together far more than turnover explains, across several days and changing opponents, are reported once as a group for review.

A Hold'em hand is analysed when at least two humans were dealt in, including at tables that also seat bots: bot stacks and actions are used only to replay the hand, and every statistic is computed between humans (principle 8). Hands with a single human are outside the Hold'em behaviour analysis. Engine-blind hands are loaded, since the public action record needs no hole cards, but they are stored without decision times or decision context. They currently count only towards how often the same accounts play together, and checks that read hole cards skip them. Two kinds of pattern check read hole cards, and their records are staff-only: better-hand folds, and backing off when one particular opponent holds strength they have not yet shown in the betting. Separate per-hand rules also read the cards of the single hand they judge. The others read the public action record, stacks and server-side decision times.

### 4.2 Zha Jin Hua (炸金花)

The game has compare (比牌) and look/blind states rather than streets, so the detectors are game-specific:

- **Conceding to one opponent.** Folding a heads-up pot to one opponent far more often than to others in the same look state.
- **Compare losses.** Repeatedly starting a compare or an all-in showdown against one opponent and losing, tested as a binomial tail against the player's own compare record, with a minimum loss size.
- **Compare avoidance.** Never choosing one opponent as a compare target although that seat was available and other players pick it; also the mutual form.
- **Transfer shapes.** Large raise then fold, several players folding into one winner without a price increase, and reciprocal showdown transfers between the same two accounts.

The nightly sweep also pools each pair's rounds across every room they shared in the recent window and applies the same pair statistics with the same thresholds, so partners who keep sessions short and change rooms still accumulate a sample. Pooled leads go to the staff queue only; there is no live table to notify.

### 4.3 Niu Niu (牛牛)

There is no folding and cards stay hidden until the reveal, so what two accounts can coordinate is stake size and the banker role:

- **Feeding the bank.** Betting near the maximum whenever a partner holds the bank and much lower into other bankers.
- **Mutual minimum.** Two players betting the minimum only when the other is banker.
- **Bank hand-off.** One banker repeatedly passing the bank to the same partner.
- **Timing correlation** between two seats, which needs a third human as baseline.

Each settled hand stores card-free seat facts with the round, and a room's watcher reloads its recent hands after a server restart, so a restart does not reset the evidence.

Timeout defaults and stake-limited bets are not counted as choices.

### 4.4 Tournaments

- Tournament hands are replayed by the tournament engine into the same public-action form and run through the Hold'em detectors, partitioned by event, table, blind level, table size, remaining-field stage and stack-depth bucket.
- A tournament seat requires a device location. Two entrants at the same table whose reported locations are close to each other are announced at the table and recorded as a staff case that holds no coordinates. The case also counts what else ties the two accounts (device or browser values and uncrowded addresses both used in the last 30 days, registrations within ten minutes of each other); staff are paged only when it finds something, and a pair tied by location alone waits in the review queue. Entrants connected from the same address or the same browser installation are checked while the event runs.
- An entrant who loses a whole stack unusually early is sent for review together with linked accounts.
- These comparisons do not model ICM or bounty incentives. Tournament play has legitimate reasons to avoid confrontation near a pay jump, which is why these stay review leads.

### 4.5 Identity linkage

- **Concurrent shared address.** Two or more accounts seated at one table at the same moment from one client address. The concurrent form has the lowest false-positive rate; it is still weak evidence (household, office, carrier NAT) and carries a low severity.
- **Recent shared sign-in address.** Two registered accounts seated together whose latest sign-ins from one address fall within 24 hours of each other in the last 30 days, where at most three accounts have ever signed in from that address. It covers accounts that connect at different times or switch to mobile data after sitting down; busier addresses (carrier, campus, office, VPN) link nobody. Evidence keeps a keyed hash of the address, never the address.
- **Same network segment plus nearby location.** A reminder at the table, with no case and no restriction.
- **Shared browser installation.** A random first-party cookie, stored as a hash, links accounts used from the same browser profile. It is not a hardware fingerprint and is treated as an association, not an identity.
- **Shared device cookie or browser id.** The server-signed device cookie and the client-reported browser id of registered accounts, both stored as hashes, link co-seated accounts the same way; a pair gets one lead, named after its strongest link.
- **Corroboration ranking.** A lead's severity rises by one for each other detector family that has an undismissed lead on the same players within 30 days, and by one more when account linkage and a behaviour lead coexist (maximum 5). All linkage leads count as one family. Severity only orders the staff review queue; it triggers no penalty.

### 4.6 Automation and real-time assistance

- **Timing regularity.** A lead needs many manual, non-instant decisions across independent hands, several action kinds and several streets, with a timing spread too narrow for a person. It is a behavioural lead; it does not claim that software was observed.
- **Solver agreement** is supplementary context only after the timing requirement is met. It is never standalone evidence.
Built-in Shark advice is on by default in Hold’em, including all-human bean tables and tournaments. It can include reads on individual opponents based on play across tables. We also estimate flows across games from human net settlements, including multiway hands, hands with bots and losses from multiple new accounts to one recipient. We review unusual folds and chip movements in Hold’em and Short Deck and unusually regular decision times in Niuniu and Zha Jin Hua. Estimates and timing patterns are review leads only.

- **Own tools.** The site's separate solver, equity and coach tools stay available during live hands and tournaments. Using them is allowed and creates no lead.
- Nothing on the player's device is inspected.

### 4.7 Bean-transfer farming

A separate guard watches the economy rather than the table:

- **Gift funnels.** Many fresh accounts with little or no play gifting to one recipient. The senders are acted on; the recipient is only reported, because gifts are unsolicited and anyone could otherwise get a player frozen by gifting to them.
- **Settled heads-up tables, gold beans and points alike.** One side losing repeatedly to the other within 7 days, over at least 10 hands and the amount threshold. Amounts are measured in the blinds or antes of each hand, so the same play reads the same at every table and in either currency; the two currencies are counted apart and never added together. Losing a lot is not penalized by itself, and results alone go to staff. Automatic action also needs one of these:
  - The server has recorded both accounts on one qualifying device it signed, the link is recent and staff have not reset it: both are frozen permanently.
  - In Hold'em, the losing side's own actions, in two kinds counted separately and never added together. Hands a single-hand rule already covers count in neither. Giveaway folds: in 10 of the latest 12 lost hands the player folded by hand with at least 20 big blinds committed, either with nothing to call, or after committing at least a third of the stack while the recorded equity clearly justified the call. Weak calls: in at least 10 of the latest lost hands (up to 60), and at least a fifth of them, the player called at least 20 big blinds without a pair or a draw while behind the opponent's hand and with less equity than the price required. Each such call must also pay at least a quarter of the effective pot immediately after calling, excluding any unmatched bet. When the amount given up in either kind also reaches the threshold, only the losing side is frozen permanently, and staff review the winner.
- **Registration and referral farming.** Signup bursts on disposable email domains (static list, mail-exchanger lookup and behaviour-based confirmation), and referral clusters. Volume alone only alerts.
- There is no general warning-first order. Each rule has its own action, and a corroborated heads-up gold bean transfer above is frozen permanently at once. Staff can release any automatic action.
- What happens to assets after a permanent freeze is a separate policy, not part of any detector: accounts frozen permanently for collusion or prohibited transfers lose available gold beans and memberships, whether it happened at gold bean or points tables, except for hands played before that rule took effect and the standard Hold'em two-player pot concession rule.

## 5. Review and enforcement

A lead carries its supporting and baseline hand IDs, sample counts, the comparison context, the rule version and the known limitations of the rule. Staff read the hands. Confirmed collusion leads to a warning or an account freeze; serious cases lead to a permanent freeze and forfeiture of available beans. A lead by itself changes nothing on the account.

## 6. Known limits

- **No labelled ground truth.** The thresholds are conservative heuristics chosen by reading real cases. Precision and recall have not been measured, and the confidence intervals are screening devices under repeated comparisons, not probabilities of cheating.
- **Sparse pairs.** Two specific players meet in a fraction of hands. Short-lived or low-volume partnerships can stay below the minimum sample.
- **Shared households.** People who live or work together share addresses and devices and often play together. Linkage signals alone are therefore low severity.
- **No client attestation.** The server sees actions and timing. It cannot see a second screen, a phone call or software on another device.
- **Tournament incentives** (ICM, bounties) are not modelled.
- This is review support built by a small team. It is not a claim of parity with a commercial integrity department, and it does not make any game uncheatable.

## 7. Prior art and references

Chinese-language technical material on this subject is scarce; the list below is repeated in the Chinese version with a one-line summary each.

### Research

- Mazrooei, Archibald, Bowling, "Automating Collusion Detection in Sequential Games" (AAAI 2013), <https://poker.cs.ualberta.ca/publications/AAAI13.pdf>; thesis <https://poker.cs.ualberta.ca/publications/mazrooei.msc.pdf>. Builds a "collusion table": for each ordered pair, the summed change in one player's estimated value caused by the other's decisions, using a value function from a base strategy. Pairs are ranked by total and marginal impact for human investigation. No threshold; tested on synthetic three-player limit Hold'em only, and the authors note that accidental colluders also rank high.
- Bonjour, Aggarwal, Bhargava, "Information theoretic approach to detect collusion in multi-agent games" (UAI 2022), <https://proceedings.mlr.press/v180/bonjour22a/bonjour22a.pdf>. Influence between two players is the conditional mutual information of their actions given state, minus the strongest third-player influence; collusion is declared when it is high in both directions. Tested on synthetic three-player Leduc Hold'em.
- Yan, "Collusion Detection in Online Bridge" (AAAI 2010), <https://cdn.aaai.org/ojs/7531/7531-13-11061-1-2-20201228.pdf>. A challenge paper: flag an action that is justifiable only with knowledge of the partner's cards. An indicator for expert review, not an implementation.
- Smed, Knuutila, Hakonen, "Towards swift and accurate collusion detection" (2007), <https://people.rennes.inria.fr/Sophie.Pinchinat/PAKUdir/inpSmKnHa07a.pdf>, following "Can we prevent collusion in multiplayer online games?" (2006). A classification of collusion by agreement and mechanism, and two evaluation criteria for any detector: accuracy and swiftness. No concrete detector.
- Vallvé-Guionnet, "Finding colluders in card games" (ITCC 2005), DOI 10.1109/ITCC.2005.153. Cited for completeness; we could not obtain the full text and do not summarise its method.

We found no peer-reviewed work from 2015 onward on graph or community detection, timing correlation, tournament-specific dumping or solver-assistance detection for poker. That absence is itself worth knowing.

### Open competition and code

- Kaggle, "Detect Suspicious Value Transfers in Poker", <https://www.kaggle.com/competitions/detect-suspicious-value-transfers-in-poker>. Two million synthetic six-max hands with planted directed transfer, soft play and coordinated isolation. The data includes all hole cards and has no action timing.
- Public solutions: <https://github.com/stonesalltheway1/poker-collusion-detection>, <https://github.com/nanare-sudo/kaggle-poker-detect-sus-solution>, <https://github.com/talhabacak/poker-collusion-brothers>. Common ground across them: per-pair, per-hand features (folding while ahead of the partner, weak calls into the partner, no raise-back, raise-caller-reraise sandwiches, expected-value "gifts"); normalisation against the player's own behaviour towards other opponents (leave-one-out baselines, shrunk log-lift, binomial tails); and action-surprise scores from a learned policy model, conditioned on whether the partner is still in the hand. The authors report own-baseline lift and partner-conditioned surprise as the most predictive features, and seating or graph features as close to uninformative on this data.
- <https://github.com/Texonja/plo-multiaccount-detector>: links accounts of one person by likelihood ratios over playing-style frequencies; bet sizing is its most informative group.
- <https://github.com/Jakeminator123/poker-integrity-dashboard>: a client-side scanner for automation (input-interval regularity, processes, virtual machines), not a pair detector.

### Patents

- US 7,699,702, <https://patents.google.com/patent/US7699702B2/en>. For each pair, the ratio of cumulative outcomes to cumulative wagers over hands both entered; an indicator above a threshold, with suspension and same-location separation in dependent claims.
- US 7,604,541, <https://patents.google.com/patent/US7604541B2/en>. Scores a pair's logged actions and hidden cards under collusive and non-collusive Bayesian-network models and notifies the operator.
- US 7,883,412, <https://patents.google.com/patent/US7883412B2/en>; US 9,652,931, <https://patents.google.com/patent/US9652931B2/en>; US 8,360,838, <https://patents.google.com/patent/US8360838B2/en>. Variants on outcome-ratio change, deviation from a player's own historical profile when an action produces a large transfer, and a two-stage financial-then-behavioural screen.

### Regulator standards

None of these states a numeric threshold; they say what an operator must be able to do.

- UK Gambling Commission, RTS 11, <https://www.gamblingcommission.gov.uk/standards/remote-gambling-and-software-technical-standards/rts-11-limiting-collusion-and-cheating>. Deter, prevent and detect collusion; record tables, results and actions; look for players who often share tables, same-address players, chip dumping and unusual statistics; publish the cheating policy.
- GLI-19 v3.0, <https://gaminglabs.com/wp-content/uploads/2024/06/GLI-19-Interactive-Gaming-Systems-v3.0.pdf>. One seat per player per session; track each player's opponents; detect irregular wager patterns (chip dumping, soft play) and unauthorised software; give players a reporting channel.
- Nevada Regulation 5A, <https://www.gaming.nv.gov/uploadedFiles/gamingnvgov/content/Home/Features/Regulation5A.pdf>. Play between human individuals only; prevention of collusion; one account and one seat.
- New Jersey N.J.A.C. 13:69O-1.4, <https://www.law.cornell.edu/regulations/new-jersey/N-J-A-C-13-69O-1-4>. The system must detect and report suspicious behaviour including collusion.
- Ontario AGCO, Registrar's Standards for Internet Gaming, <https://agco.ca/en/book/export/html/245361>. Standards 4.17–4.23: collusion and bot detection, logging, a reporting process, no second seat.

### Operator practice

- Replay Poker (play money), <https://www.casino.org/replaypoker/help/playbook>. Prohibits collusion, soft play and chip dumping; keeps players from one household or address out of the same small game; penalties from warning to permanent ban.
- PokerStars, GGPoker, partypoker, 888poker and WPT Global publish policies and periodic enforcement figures rather than algorithms. Trade-press summaries: <https://www.pokernews.com/news/2022/04/what-data-pokerstars-tracks-game-integrity-team-cheating-41085.htm>, <https://www.pokernews.com/news/2019/04/partypoker-closes-277-bot-accounts-returns-735k-33852.htm>, <https://pokerfuse.com/news/poker-room-news/222292-wpt-global-shares-first-ever-cheating-report/>. Common elements: decision timing and input data, device and network identifiers, hand-history review by a dedicated team, account closure and redistribution of confiscated funds.
- GeoComply, <https://www.geocomply.com/poker-integrity/>. Vendor description of location and device signals for poker: accounts operating close to each other, shared device fingerprints, remote-access tools, virtual machines.
