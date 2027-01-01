//! Shared, network-free document and pre-draw receipt verification.
use crate::room_evidence::{self, Game, Kinds, Terminal};
use crate::{evidence::SignedEvidence, roulette, sicbo, yuxiaxie};
use serde_json::{json, Value};

/// The dealer-room game whose signed evidence a document carries.
#[derive(Clone, Copy)]
pub enum SignedRoom {
    Sicbo,
    Roulette,
    Yuxiaxie,
}

/// Run a function generic over the game for `$room`.
macro_rules! per_room {
    ($room:expr, $function:ident($($argument:expr),*)) => {
        match $room {
            SignedRoom::Sicbo => $function::<sicbo::Room>($($argument),*),
            SignedRoom::Roulette => $function::<roulette::Room>($($argument),*),
            SignedRoom::Yuxiaxie => $function::<yuxiaxie::Room>($($argument),*),
        }
    };
}

impl SignedRoom {
    fn kinds(self) -> &'static Kinds {
        match self {
            Self::Sicbo => &sicbo::Room::KINDS,
            Self::Roulette => &roulette::Room::KINDS,
            Self::Yuxiaxie => &yuxiaxie::Room::KINDS,
        }
    }

    fn verify(self, proof: &Value, pinned_key: Option<&str>) -> Result<Value, String> {
        match self {
            Self::Sicbo => sicbo::verify_with_key(proof, pinned_key),
            Self::Roulette => roulette::verify_room_with_key(proof, pinned_key),
            Self::Yuxiaxie => yuxiaxie::verify_with_key(proof, pinned_key),
        }
    }
}

/// Accept a bare proof or the `{proof, receipt}` download envelope. A separately
/// supplied receipt takes precedence, matching the offline CLI's `--receipt`.
/// Callers must bound input bytes before JSON parsing.
pub fn verify_document(
    document: &Value,
    external_receipt: Option<&Value>,
) -> Result<Value, String> {
    verify_document_with_key(document, external_receipt, None)
}

pub fn verify_document_with_key(
    document: &Value,
    external_receipt: Option<&Value>,
    pinned_key: Option<&str>,
) -> Result<Value, String> {
    let signed = signed_room(document);
    let recovery = signed.filter(|room| is_wager_recovery(document, room.kinds()));
    let pending = recovery
        .filter(|_| document["proof"].is_null())
        .map(|room| {
            let kinds = room.kinds();
            if document["roster"].is_null() {
                json!({"kind": kinds.acceptance, "acceptance": document["acceptance"]})
            } else {
                json!({"kind": kinds.roster, "roster": document["roster"]})
            }
        });
    let proof = pending
        .as_ref()
        .unwrap_or_else(|| document.get("proof").unwrap_or(document));
    let result = match signed {
        Some(room) => room.verify(proof, pinned_key)?,
        None if pinned_key.is_some() => {
            return Err("Proof does not contain signed room evidence".into())
        }
        None => crate::verify(proof)?,
    };
    let mut result = replay_completion(document, proof, result)?;
    if let Some(opening) = document.get("private_roster") {
        if proof["kind"] != "lucky-draw" {
            return Err("Private roster opening requires a Lucky Draw proof".into());
        }
        result["verified_roster"] = crate::bean_tools::open_roster(&result, opening)?;
    }
    let (external_shoe_receipt, external_receipt) = external_receipt
        .filter(|receipt| {
            document.get("shoe_shuffle").is_some()
                && receipt["terms"]["kind"] == crate::baccarat::shuffle::GAME
        })
        .map_or((None, external_receipt), |receipt| (Some(receipt), None));
    if let Some(shuffle) = document.get("shoe_shuffle") {
        use crate::baccarat::{self, shuffle as verifier};
        if proof["kind"] != baccarat::GAME {
            return Err("A linked shoe shuffle requires a Baccarat round proof".into());
        }
        let checked = verifier::verify(shuffle)?;
        let plan = &proof["plan"];
        if plan["shuffle"] != checked["plan"]
            || plan["shoe_id"] != checked["plan"]["draw_id"]
            || plan["shoe_root"] != checked["shoe_root"]
            || plan["card_count"] != checked["card_count"]
        {
            return Err("Baccarat shuffle differs from the round's committed shoe".into());
        }
        let matched = external_shoe_receipt
            .or_else(|| document.get("shoe_shuffle_receipt"))
            .filter(|receipt| !receipt.is_null())
            .map(|receipt| match_receipt(shuffle, receipt))
            .transpose()?
            .is_some();
        result["shoe_shuffle_verified"] = json!(true);
        result["shoe_shuffle_receipt_matched"] = json!(matched && external_shoe_receipt.is_some());
    }
    let observed_match = match_observed(proof, &result, document.get("observed"))?;
    let receipt = external_receipt
        .or_else(|| document.get("receipt"))
        .filter(|r| !r.is_null());
    let wager = if let Some(room) = recovery {
        if document.get("proof").is_none()
            || document.get("roster").is_none()
            || document["acceptance"].is_null()
        {
            return Err(format!(
                "Incomplete {} wager recovery document",
                room.kinds().name
            ));
        }
        let roster = roster_evidence(proof, room.kinds());
        if &document["roster"] != roster {
            return Err("Recovered roster differs from the proof".into());
        }
        Some(per_room!(
            room,
            verify_wager_status(proof, &document["acceptance"], pinned_key)
        )?)
    } else {
        None
    };
    let signed_wager = receipt.and_then(|receipt| {
        [
            SignedRoom::Sicbo,
            SignedRoom::Roulette,
            SignedRoom::Yuxiaxie,
        ]
        .into_iter()
        .find(|room| receipt["kind"] == room.kinds().acceptance)
        .map(|room| (room, receipt))
    });
    let receipt_match = match (signed_wager, receipt) {
        (Some((room, receipt)), _) => per_room!(room, match_signed_wager(proof, receipt))?,
        (None, Some(receipt)) if proof["kind"] == crate::baccarat::shuffle::GAME => {
            match_receipt(proof, receipt)?;
            if external_receipt.is_some() {
                "commitment_only"
            } else {
                "not_provided"
            }
        }
        (None, Some(receipt)) => match_receipt(proof, receipt)?,
        (None, None) => wager
            .as_ref()
            .map_or("not_provided", |(_, status)| wager_match(status)),
    };
    let mut response = json!({
        "outcome": "replayed",
        "receipt_match": receipt_match,
        "observed_match": if observed_match { "matched" } else { "not_provided" },
        "result": result,
        "evidence_key": if signed.is_some() {
            if pinned_key.is_some() { "pinned" } else { "supplied_with_proof" }
        } else { "not_applicable" },
        "scope": "Checks the published algorithm and supplied receipt. A local receipt is not a signed timestamp, ledger audit, availability guarantee, or proof of the deployed binary."
    });
    if proof["kind"] == roulette::ROOM_GAME && roulette::is_unsigned_payout(proof) {
        let scope = response["scope"].as_str().unwrap_or_default();
        response["scope"] = json!(format!("{scope}{}", roulette::UNSIGNED_PAYOUT_SCOPE));
    }
    if let Some((revision, status)) = wager {
        response["wager_revision"] = json!(revision);
        response["wager_status"] = json!(status);
    }
    Ok(response)
}

fn replay_completion(document: &Value, proof: &Value, mut result: Value) -> Result<Value, String> {
    let Some(completion) = document.get("completion") else {
        return Ok(result);
    };
    if proof["kind"] != "2048" {
        return Err("Completion replays require a 2048 proof".into());
    }
    let actions = completion["actions"]
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= 8192)
        .ok_or("Invalid 2048 action count")?;
    let actions: Vec<String> = actions
        .iter()
        .map(|a| a.as_str().map(str::to_owned).ok_or("Invalid 2048 action"))
        .collect::<Result<_, _>>()?;
    let seed = result["seed"]
        .as_u64()
        .and_then(|seed| u32::try_from(seed).ok())
        .ok_or("Invalid 2048 seed")?;
    if !crate::puzzle2048::completed(seed, &actions) {
        return Err("The supplied 2048 replay did not validly reach its target".into());
    }
    if completion["refund"] != crate::puzzle2048::COMPLETION_REFUND {
        return Err("Displayed refund differs from the 2048 rules".into());
    }
    result["completion"] = json!({
        "target_reached": true,
        "actions": actions.len(),
        "expected_refund": crate::puzzle2048::COMPLETION_REFUND,
    });
    Ok(result)
}

fn is_wager_recovery(document: &Value, kinds: &Kinds) -> bool {
    document["kind"] == kinds.recovery
        || (document.get("roster").is_some() && document.get("proof").is_some())
}

/// The game of a document's signed room evidence: a wager recovery record, a
/// roster, acceptance or void exported on its own, or a settled round proof
/// carrying its `audit`.
pub fn signed_room(document: &Value) -> Option<SignedRoom> {
    let proof = document.get("proof").unwrap_or(document);
    let kind = proof["kind"].as_str();
    let rooms = [
        SignedRoom::Sicbo,
        SignedRoom::Roulette,
        SignedRoom::Yuxiaxie,
    ];
    rooms
        .into_iter()
        .find(|room| {
            let kinds = room.kinds();
            document["kind"] == kinds.recovery
                || kind.is_some_and(|kind| {
                    [kinds.void, kinds.acceptance, kinds.roster].contains(&kind)
                        || (kind == kinds.room && proof.get("audit").is_some())
                })
        })
        .or_else(|| {
            // A `{roster, proof}` record without its recovery kind.
            (document.get("roster").is_some() && document.get("proof").is_some()).then_some(
                if kind == Some(roulette::ROOM_GAME) {
                    SignedRoom::Roulette
                } else if kind == Some(yuxiaxie::ROOM_GAME) {
                    SignedRoom::Yuxiaxie
                } else {
                    SignedRoom::Sicbo
                },
            )
        })
}

fn roster_evidence<'a>(proof: &'a Value, kinds: &Kinds) -> &'a Value {
    match proof["kind"].as_str() {
        Some(kind) if kind == kinds.room => &proof["audit"]["roster"],
        Some(kind) if kind == kinds.roster || kind == kinds.void => &proof["roster"],
        _ => &Value::Null,
    }
}

fn signed_evidence(value: &Value) -> Result<SignedEvidence, String> {
    serde_json::from_value(value.clone()).map_err(|error| error.to_string())
}

fn verify_wager_status<G: Game>(
    proof: &Value,
    value: &Value,
    pinned_key: Option<&str>,
) -> Result<(u64, &'static str), String> {
    let kinds = &G::KINDS;
    let name = kinds.name;
    let acceptance = signed_evidence(value)?;
    let roster_value = roster_evidence(proof, kinds);
    let void = proof["kind"] == kinds.void;
    let proof_key = if void {
        proof["terminal"]["public_key"].as_str()
    } else if proof["kind"] == kinds.acceptance {
        proof["acceptance"]["public_key"].as_str()
    } else {
        roster_value["public_key"].as_str()
    };
    let key = pinned_key
        .or(proof_key)
        .ok_or_else(|| format!("Missing {name} evidence key"))?;
    let claim = room_evidence::verify_acceptance::<G>(&acceptance, key)?;
    if let Some(bettor) = proof["audit"]
        .get("acceptance")
        .filter(|bettor| !bettor.is_null())
    {
        if bettor != value {
            return Err("Settled wager differs from the supplied signed acceptance".into());
        }
    }
    if void {
        let terminal: Terminal<G::Outcome> = signed_evidence(&proof["terminal"])?.verify(key)?;
        if claim.round_id != terminal.round_id
            || claim.commitment != terminal.commitment
            || claim.accepted_at_ms > terminal.recorded_at_ms
        {
            return Err("Void differs from the signed acceptance".into());
        }
    }
    let status = if !roster_value.is_null() {
        let roster = room_evidence::verify_roster::<G>(&signed_evidence(roster_value)?, key)?;
        if room_evidence::acceptance_in_roster::<G>(&acceptance, &claim, &roster)? {
            "active"
        } else if claim.wager.is_none() && claim.accepted_at_ms <= roster.locked_at_ms {
            "accepted_cancellation"
        } else {
            "not_in_locked_roster"
        }
    } else if void {
        "void_without_roster"
    } else if proof["kind"] == kinds.acceptance && proof["acceptance"] == *value {
        "pending_roster"
    } else {
        return Err(format!(
            "Signed {name} acceptance requires matching round evidence"
        ));
    };
    Ok((claim.revision, status))
}

fn wager_match(status: &str) -> &'static str {
    if status == "active" {
        "matched"
    } else {
        "commitment_only"
    }
}

fn match_signed_wager<G: Game>(proof: &Value, receipt: &Value) -> Result<&'static str, String> {
    // A signed acceptance exists only for a round with signed evidence.
    if proof["kind"] == G::KINDS.room && proof.get("audit").is_none_or(Value::is_null) {
        return Err(format!("missing signed {} proof", G::KINDS.name));
    }
    let (_, status) = verify_wager_status::<G>(proof, &receipt["acceptance"], None)?;
    if status == "not_in_locked_roster" {
        return Err(format!(
            "Signed {} acceptance is absent from this roster",
            G::KINDS.name
        ));
    }
    Ok(wager_match(status))
}

/// A void names the round and commitment the saved receipt was made against.
fn match_void<G: Game>(proof: &Value, receipt: &Value) -> Result<&'static str, String> {
    let terminal = signed_evidence(&proof["terminal"])?;
    let claim: Terminal<G::Outcome> = terminal.verify(&terminal.public_key)?;
    if receipt["terms"]["kind"] == G::KINDS.room
        && receipt["commitment"]["commitment"] == claim.commitment
        && receipt["commitment"]["draw_id"] == claim.round_id
    {
        Ok("commitment_only")
    } else {
        Err("Void differs from the saved commitment".into())
    }
}

/// A signed payout proof settles the wager revision, unit and seed the bettor
/// saved before betting.
fn match_signed_terms<G: Game>(proof: &Value, receipt: &Value) -> Result<(), String> {
    let name = G::KINDS.name;
    let audit = &proof["audit"];
    let acceptance = signed_evidence(&audit["acceptance"])?;
    let key = audit["roster"]["public_key"]
        .as_str()
        .ok_or_else(|| format!("Missing {name} evidence key"))?;
    let claim = room_evidence::verify_acceptance::<G>(&acceptance, key)?;
    let terms = &receipt["terms"];
    if terms["round_id"] != claim.round_id
        || terms["bet_revision"]
            .as_u64()
            .and_then(|revision| revision.checked_add(1))
            != Some(claim.revision)
        || terms["unit"] != json!(claim.unit)
        || receipt["client_seed"] != json!(claim.client_seed)
    {
        return Err(format!(
            "{name} proof differs from the saved wager revision, unit or seed"
        ));
    }
    Ok(())
}

/// Match the independently supplied game display against the replay.
fn match_observed(proof: &Value, result: &Value, observed: Option<&Value>) -> Result<bool, String> {
    let Some(observed) = observed else {
        return Ok(false);
    };
    let kind = proof["kind"].as_str().ok_or("Missing proof kind")?;
    let fields: &[&str] = match kind {
        "roulette" => &["request_id", "wagers", "number", "bet", "payout"],
        crate::roulette::ROOM_GAME => &["number", "wagers", "stake", "payout", "delta"],
        "fruit" => &[
            "request_id",
            "play",
            "cell",
            "lucky",
            "number",
            "bet",
            "payout",
        ],
        "marbles" => &["request_id", "play", "paths", "bet", "payout"],
        "slots" if result.get("reels").is_some() => {
            &["request_id", "reels", "bet", "payout", "jackpot_bonus"]
        }
        "slots" => &["request_id", "rules", "bet", "payout", "spins"],
        "claw" => &["request_id", "aim", "caught", "jackpot", "payout"],
        "2048" => &["request_id", "cost", "seed"],
        "call-fold" => &["request_id", "cost", "face", "reward"],
        "lucky-draw" => &["request_id", "cost", "roster", "index", "reward"],
        "scratch" => &[
            "cost",
            "lucky",
            "numbers",
            "prize",
            "reward_version",
            "reward",
            "reward_beans",
        ],
        "sicbo-room" => &[
            "dice",
            "total",
            "triple",
            "side",
            "stake",
            "won",
            "delta",
            "jackpot_bonus",
        ],
        "yuxiaxie-room" | yuxiaxie::ROOM_GAME | crate::yuxiaxie::BEACON_GAME => {
            &["dice", "faces", "bets", "stake", "won", "delta"]
        }
        crate::baccarat::GAME => &["result", "wager"],
        crate::tournament_deal::GAME => &["board", "board2", "holes"],
        _ => return Err("Unsupported displayed-outcome check".into()),
    };
    for &field in fields {
        let actual = observed
            .get(field)
            .ok_or("Missing displayed outcome field")?;
        let expected = if field == "request_id" {
            &proof[field]
        } else {
            &result[field]
        };
        let matches = match (kind, field) {
            ("sicbo-room", "jackpot_bonus") if expected.is_null() || expected == 0 => {
                actual.is_null() || actual == 0
            }
            ("claw", "aim") => {
                let parse =
                    |value: &Value| serde_json::from_value::<crate::claw::Aim>(value.clone());
                parse(actual).ok() == parse(expected).ok()
            }
            _ => actual == expected,
        };
        if !matches {
            return Err(format!("Displayed outcome differs from the proof: {field}"));
        }
    }
    // A grab of the fixed one-bean cabinet has no price in its result.
    if kind == "claw"
        && result
            .get("bet")
            .is_some_and(|bet| observed.get("bet") != Some(bet))
    {
        return Err("Displayed outcome differs from the proof: bet".into());
    }
    Ok(true)
}

fn match_receipt(proof: &Value, receipt: &Value) -> Result<&'static str, String> {
    if receipt["protocol"] != "bluffking-receipt-v1" {
        return Err("Unsupported saved receipt format".into());
    }
    let kind = proof["kind"].as_str().ok_or("Missing proof kind")?;
    let terms = &receipt["terms"];
    for room in [
        SignedRoom::Sicbo,
        SignedRoom::Roulette,
        SignedRoom::Yuxiaxie,
    ] {
        if kind == room.kinds().void {
            return per_room!(room, match_void(proof, receipt));
        }
    }
    if terms["kind"] != kind {
        return Err("Saved receipt game does not match".into());
    }
    if kind == "lottery" {
        if receipt["commitment"] != proof["plan"] || terms["period"] != proof["plan"]["period"] {
            return Err("Draw differs from the plan saved with the purchase receipt".into());
        }
        let observed = receipt["observed_at_ms"]
            .as_i64()
            .ok_or("Missing receipt time")?;
        let plan = &proof["plan"];
        let deadline = if plan["protocol"] == crate::lottery::PROTOCOL {
            let seed = crate::lottery::player_seed(
                terms["request_id"]
                    .as_str()
                    .ok_or("Missing purchase UUID")?,
            )?;
            if !terms["seed_commitments"].as_array().is_some_and(|hashes| {
                (1..=2).contains(&hashes.len()) && hashes.contains(&plan["seed_commitment"])
            }) || !proof["player_seeds"]
                .as_array()
                .is_some_and(|seeds| seeds.contains(&json!(seed)))
                || proof
                    .get("ticket")
                    .is_some_and(|ticket| ticket["player_seed"] != seed)
            {
                return Err("Lottery draw does not include the saved server commitment and player contribution".into());
            }
            plan["draw_at_ms"].as_i64().ok_or("Missing draw deadline")?
        } else {
            crate::beacon::round_time_ms(
                plan["beacon_round"]
                    .as_u64()
                    .ok_or("Missing archived beacon round")?,
            )
        };
        if observed <= 0 || observed >= deadline {
            return Err("Receipt was not saved before the draw".into());
        }
        if let Some(ticket) = proof.get("ticket") {
            let selections = terms["tickets"]
                .as_array()
                .ok_or("Missing saved selections")?;
            // Purchase responses and retries preserve the server's entry order.
            let saved_index = receipt
                .get("ticket_ids")
                .map(|ids| {
                    let ids = ids
                        .as_array()
                        .filter(|ids| ids.len() == selections.len())
                        .ok_or("Saved ticket IDs do not match the purchase size")?;
                    let id = ticket["id"].as_str().ok_or("Missing ticket ID")?;
                    let mut matches = ids
                        .iter()
                        .enumerate()
                        .filter(|(_, saved)| saved.as_str() == Some(id));
                    let (index, _) = matches
                        .next()
                        .ok_or("Ticket ID was not saved with this purchase")?;
                    if matches.next().is_some() {
                        return Err("Ticket ID appears more than once in the saved purchase");
                    }
                    Ok(index)
                })
                .transpose()?;
            let game = crate::lottery::Game::parse(
                proof["plan"]["game"]
                    .as_str()
                    .ok_or("Missing lottery game")?,
            )
            .ok_or("Unknown lottery game")?;
            let (base, remainder) = if terms["all_in"].as_bool() == Some(true) {
                if !proof["plan"]["protocol"]
                    .as_str()
                    .is_some_and(crate::lottery::known_protocol)
                    || terms["multiplier"].as_i64() != Some(1)
                {
                    return Err("Invalid ALL-IN receipt mode or protocol".into());
                }
                // One purchase is priced at one unit: a legacy 秒秒彩 entry
                // never shares an ALL-IN with a current one.
                let mut unit = None;
                for selection in selections {
                    let entry = crate::lottery::Entry::from_stored(game, selection)
                        .ok_or("Invalid saved ALL-IN entry")?;
                    if entry.stakes() != 1 || entry.to_value() != *selection {
                        return Err("ALL-IN requires normalized basic selections".into());
                    }
                    if *unit.get_or_insert(entry.unit(game)) != entry.unit(game) {
                        return Err("ALL-IN selections are priced at different units".into());
                    }
                }
                let unit = unit.unwrap_or_else(|| game.unit());
                let balance = terms["expected_balance"]
                    .as_i64()
                    .filter(|balance| *balance >= unit)
                    .ok_or("Missing or invalid ALL-IN balance")?;
                // A balance above the cap buys the capped number of stakes.
                let copies = crate::lottery::all_in_stakes(balance, unit);
                let groups = selections.len() as i64;
                if !game.valid_all_in_groups(groups, copies) || groups == 0 {
                    return Err("Invalid ALL-IN selection count".into());
                }
                let base = copies / groups;
                let remainder = copies % groups;
                if base + i64::from(remainder > 0) > game.ticket_multiplier_limit(unit) {
                    return Err("ALL-IN receipt exceeds ticket capacity".into());
                }
                (base, remainder)
            } else {
                (
                    terms["multiplier"]
                        .as_i64()
                        .filter(|m| (1..=game.manual_multiplier()).contains(m))
                        .ok_or("Missing saved multiplier")?,
                    0,
                )
            };
            let matches = selections.iter().enumerate().any(|(index, selection)| {
                saved_index.is_none_or(|saved| saved == index)
                    && *selection == ticket["entry"]
                    && ticket["multiplier"].as_i64()
                        == Some(base + i64::from((index as i64) < remainder))
            });
            if !matches {
                return Err("Ticket differs from saved selections or multiplier".into());
            }
            Ok(if saved_index.is_some() {
                "matched"
            } else {
                "terms_only"
            })
        } else {
            Ok("commitment_only")
        }
    } else if kind == crate::baccarat::shuffle::GAME {
        let plan = &proof["plan"];
        if receipt["commitment"] != *plan || terms["round_id"] != plan["draw_id"] {
            return Err("Baccarat shuffle differs from the saved shoe commitment".into());
        }
        let observed = receipt["observed_at_ms"]
            .as_i64()
            .ok_or("Missing receipt time")?;
        let deadline = plan["seed_deadline_ms"]
            .as_i64()
            .or_else(|| plan["beacon_at_ms"].as_i64())
            .ok_or("Missing shuffle deadline")?;
        if observed <= 0 || observed >= deadline {
            return Err("Baccarat shoe receipt was saved outside the seed window".into());
        }
        if let Some(seed) = receipt.get("client_seed").filter(|v| !v.is_null()) {
            if !seed.is_string()
                || !proof["player_seeds"]
                    .as_array()
                    .is_some_and(|seeds| seeds.contains(seed))
            {
                return Err("Baccarat shoe omits the player seed saved with the receipt".into());
            }
        }
        Ok("commitment_only")
    } else if kind == crate::tournament_deal::GAME {
        let plan = &proof["plan"];
        if terms["kind"] != kind
            || receipt["commitment"] != *plan
            || terms["round_id"] != plan["draw_id"]
        {
            return Err("Tournament deal differs from the saved commitment".into());
        }
        let seat = terms["seat"]
            .as_u64()
            .filter(|seat| *seat < 9)
            .ok_or("Missing saved seat")?;
        let cards = proof["holes"][seat.to_string()]
            .as_array()
            .ok_or("Missing own card openings")?;
        let actual = cards
            .iter()
            .map(|card| {
                let id = u8::try_from(card["card"].as_u64()?).ok()?;
                crate::tournament_deal::card_code(id)
            })
            .collect::<Option<Vec<_>>>()
            .ok_or("Invalid own card openings")?;
        if json!(actual) != terms["cards"] {
            return Err("Tournament hole cards differ from the saved cards".into());
        }
        if let Some(observed) = receipt.get("tournament_cards") {
            let result = crate::tournament_deal::verify(proof)?;
            for field in ["board", "board2"] {
                if observed.get(field) != result.get(field) {
                    return Err("Tournament board differs from the saved result".into());
                }
            }
            let holes = observed["holes"]
                .as_object()
                .ok_or("Missing saved hole cards")?;
            for (seat, slots) in holes {
                let slots = slots
                    .as_array()
                    .filter(|pair| pair.len() == 2)
                    .ok_or("Invalid saved hole cards")?;
                for (i, card) in slots.iter().enumerate() {
                    if !card.is_null() && *card != result["holes"][seat][i] {
                        return Err("Tournament shown card differs from the saved result".into());
                    }
                }
            }
            return Ok(if observed["holes"] == result["holes"] {
                "matched"
            } else {
                "commitment_only"
            });
        }
        Ok("commitment_only")
    } else if matches!(kind, crate::yuxiaxie::BEACON_GAME | crate::baccarat::GAME) {
        if receipt["commitment"] != proof["plan"] || terms["round_id"] != proof["plan"]["draw_id"] {
            return Err("Round differs from the plan saved before betting".into());
        }
        if kind == crate::yuxiaxie::BEACON_GAME {
            let observed = receipt["observed_at_ms"]
                .as_i64()
                .ok_or("Missing receipt time")?;
            let round = proof["plan"]["beacon_round"]
                .as_u64()
                .ok_or("Missing beacon round")?;
            if observed >= crate::beacon::round_time_ms(round) {
                return Err("Receipt was saved after the beacon round was published".into());
            }
            if proof["stake"].as_i64().is_some() {
                if terms["bets"] != proof["bets"] || terms["stake"] != proof["stake"] {
                    return Err("Wager differs from the terms saved before betting".into());
                }
                return Ok("matched");
            }
        }
        if kind == crate::baccarat::GAME {
            if let Some(wager) = proof.get("wager").filter(|wager| wager.is_object()) {
                if terms["bets"] != wager["bets"] || terms["stake"] != wager["stake"] {
                    return Err("Wager differs from the terms saved before betting".into());
                }
                return Ok("matched");
            }
        }
        Ok("commitment_only")
    } else {
        let reveal: crate::proof::Reveal =
            serde_json::from_value(proof["reveal"].clone()).map_err(|e| e.to_string())?;
        if serde_json::to_value(&reveal.commitment).map_err(|e| e.to_string())?
            != receipt["commitment"]
        {
            return Err("Revealed seed differs from saved commitment".into());
        }
        if !matches!(
            kind,
            "sicbo-room" | "yuxiaxie-room" | yuxiaxie::ROOM_GAME | crate::roulette::ROOM_GAME
        ) && receipt["client_seed"] != reveal.client_seed
        {
            return Err("Client seed differs from saved challenge".into());
        }
        if matches!(
            kind,
            "sicbo-room" | "yuxiaxie-room" | yuxiaxie::ROOM_GAME | crate::roulette::ROOM_GAME
        ) {
            // A public proof has no wager to compare, including when one was refused.
            if proof.get("stake").is_none()
                && !(kind == roulette::ROOM_GAME && roulette::is_unsigned_payout(proof))
            {
                return Ok("commitment_only");
            }
            let seed = receipt["client_seed"]
                .as_str()
                .ok_or("Missing player seed saved with the wager")?;
            let included = proof["player_seeds"]
                .as_array()
                .is_some_and(|seeds| seeds.iter().any(|entry| entry.as_str() == Some(seed)));
            if !included {
                return Err("Round does not include the player seed saved with the wager".into());
            }
        }
        if kind == "sicbo-room" && proof.get("stake").is_some() {
            if proof.get("audit").is_none() {
                return Err("Missing signed Sic Bo proof".into());
            }
            match_signed_terms::<sicbo::Room>(proof, receipt)?;
            match (
                terms["unit"].as_str(),
                proof.get("jackpot_seed"),
                proof.get("jackpot_bonus"),
            ) {
                (Some("beans"), Some(seed), Some(_))
                    if receipt.get("client_seed") == Some(seed) => {}
                (Some("practice"), None, None) => {}
                _ => return Err("Jackpot proof differs from the saved wager unit or seed".into()),
            }
        }
        // Rounds settled before roulette rooms signed their evidence carry none;
        // the bettor's own receipt time bounds when such a round can have run.
        if kind == roulette::ROOM_GAME && roulette::is_unsigned_payout(proof) {
            let observed = receipt["observed_at_ms"]
                .as_u64()
                .ok_or("Missing or invalid receipt time")?;
            roulette::check_unsigned_receipt_time(&reveal, observed)?;
        } else if kind == roulette::ROOM_GAME && proof.get("stake").is_some() {
            match_signed_terms::<roulette::Room>(proof, receipt)?;
        } else if kind == yuxiaxie::ROOM_GAME && proof.get("stake").is_some() {
            match_signed_terms::<yuxiaxie::Room>(proof, receipt)?;
        }
        if crate::solo::supports(kind) {
            crate::solo::match_terms(proof, terms)?;
        }
        if kind == "scratch" {
            if terms["reward_version"] != proof["reward_version"] {
                return Err("Service reward version differs from saved purchase terms".into());
            }
            if terms["all_in"].as_bool() == Some(true) {
                let cost = terms["cost"]
                    .as_i64()
                    .filter(|cost| crate::scratch::valid_face(*cost))
                    .ok_or("Invalid scratch face value")?;
                let balance = terms["expected_balance"]
                    .as_i64()
                    .filter(|balance| *balance >= cost)
                    .ok_or("Missing or invalid scratch ALL-IN balance")?;
                let count = terms["count"].as_u64().ok_or("Missing scratch count")?;
                if count != crate::scratch::all_in_count(balance, cost) as u64 {
                    return Err("Scratch ALL-IN count differs from saved balance".into());
                }
            } else if ![1, 5, 10].contains(&terms["count"].as_u64().unwrap_or(0)) {
                return Err("Invalid ordinary scratch count".into());
            }
        }
        let fields: &[&str] = if kind == "scratch" {
            &["cost", "count"]
        } else if kind == crate::roulette::ROOM_GAME && proof.get("stake").is_some() {
            &["wagers", "stake"]
        } else if matches!(kind, "yuxiaxie-room" | yuxiaxie::ROOM_GAME)
            && proof.get("stake").is_some()
        {
            &["bets", "stake"]
        } else if proof.get("stake").is_some() {
            &["side", "stake"]
        } else {
            &[]
        };
        for field in fields {
            if terms[*field].is_null() || terms[*field] != proof[*field] {
                return Err(format!("Saved wager parameter differs: {field}"));
            }
        }
        Ok("matched")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proof::{commit, Reveal};

    #[test]
    fn completion_replays_client_moves_and_checks_the_refund() {
        // Winning sequence generated with the H5 engine on the proof's seed.
        let moves = concat!(
            "rrdudddrdddldlllldddldrlddlddldrdldldddrrdlddrlldldrddrdrrrddddllldrdldrlddrddlldddrdrrdrdddlldrddld",
            "drdrldrdrrddrdddrdrrdllllldlddrdrdddlrrddlddrdldrldldddddldlddrdlrdrrdrddrrrddrrdllddldrdldddrdrdrdr",
            "rrddrrdllddrdrrdrrrrdrdrrrddrlrrlldrdrdrrdldllddrdrldrdldlddrdrdrrrlddrrddldrlldlddrdlrrddddddrrdlld",
            "dldrdldrdddllllrldrdrrrdllddrrddlldrrdddddrrrdrrrrdrrdrddlldlrddrdlldlddrdddddrdldlrdrrdrddddrrlrdrr",
            "lldllddrrdlrdlrdddldrddlddlrrddrllddrdrrrrdrddrddldrdrdrrddrdldlddrrrdrldlrrdlllldlddddddrldlddddlll",
            "drdlldddrldddrddrdlddrdldlrlddrdllllddrdrdrdldrdlrdldrdldlrdrrdrrddrrdrrrdrrldlddrdrlrddlldrddrddddl",
            "lllddrdrrrdldrddrdrddrrrdrrrrrdddldrddldrrdldddrddrrdrrddddldrdddrrdlddrrdldrddrldrdldrdrrdrrdllddrr",
            "ddddlrdrdrrrrddrldrdrdldrddlldrrdrdrdrrdllldrdlrddrdlllddddrrddrdrrdrrrddrlrrdrdldrrdddddddlldrlrddr",
            "drdrddrddlddrdrddrddrddrrrddrlddrrdrrrrrlrrdrrdrdddllldlldrdldrrrdrrrrrrrrrdddrdldrdrdrdldrlrrddldld",
            "rdlrdrldrddlrdlddldldrrrdlll"
        );
        let actions: Vec<_> = moves
            .bytes()
            .map(|step| match step {
                b'u' => "up",
                b'd' => "down",
                b'l' => "left",
                b'r' => "right",
                _ => unreachable!(),
            })
            .collect();
        let request_id = "00000000-0000-4000-8000-000000000001";
        let server_seed = "00".repeat(32);
        let client_seed = "01".repeat(32);
        let commitment = commit("2048", request_id, &server_seed).unwrap();
        let mut document = json!({
            "proof": {
                "kind": "2048", "request_id": request_id,
                "reveal": Reveal { commitment: commitment.clone(), server_seed, client_seed: client_seed.clone() },
                "result": {"cost": 1, "seed": 1693791216}
            },
            "receipt": {
                "protocol": "bluffking-receipt-v1", "commitment": commitment, "client_seed": client_seed,
                "terms": {"kind": "2048", "request_id": request_id, "cost": 1}
            },
            "completion": {"actions": actions, "refund": 1}
        });
        let checked = verify_document(&document, None).unwrap();
        assert_eq!(checked["receipt_match"], "matched");
        assert_eq!(checked["result"]["completion"]["target_reached"], true);

        document["completion"]["refund"] = json!(2);
        assert!(verify_document(&document, None).is_err());
        document["completion"]["refund"] = json!(1);
        document["completion"]["actions"][0] = json!("undo");
        assert!(verify_document(&document, None).is_err());
    }

    #[test]
    fn room_receipt_distinguishes_the_round_from_a_settled_wager() {
        let player_seed = "22".repeat(32);
        let server_seed = "11".repeat(32);
        let commitment = commit("sicbo-room", "receipt-test", &server_seed).unwrap();
        let mut proof = json!({
            "kind": "sicbo-room",
            "reveal": Reveal { commitment: commitment.clone(), server_seed, client_seed: String::new() },
            "player_seeds": [player_seed],
        });
        let mut receipt = json!({
            "protocol": "bluffking-receipt-v1",
            "commitment": commitment,
            "terms": {"kind": "sicbo-room", "unit": "practice", "side": "big", "stake": 20}
        });
        assert_eq!(match_receipt(&proof, &receipt).unwrap(), "commitment_only");

        proof["side"] = json!("big");
        proof["stake"] = json!(20);
        assert!(match_receipt(&proof, &receipt).is_err());
        receipt["client_seed"] = json!(player_seed);
        assert_eq!(
            match_receipt(&proof, &receipt).unwrap_err(),
            "Missing signed Sic Bo proof"
        );
    }

    #[test]
    fn lottery_receipt_distinguishes_a_plan_terms_and_ticket_id() {
        let request = "00000000-0000-4000-8000-000000000001";
        let seed = crate::lottery::player_seed(request).unwrap();
        let plan = json!({"period": 1, "game":"fucai3d", "protocol":crate::lottery::PROTOCOL,
            "draw_at_ms":3000, "seed_commitment":"ab".repeat(32)});
        let entry = json!({"numbers": [1, 2, 3]});
        let other_entry = json!({"numbers": [3, 4, 5]});
        let mut proof = json!({"kind": "lottery", "plan": plan, "player_seeds":[seed]});
        let mut receipt = json!({
            "protocol": "bluffking-receipt-v1",
            "commitment": plan,
            "observed_at_ms": 1,
            "terms": {"kind": "lottery", "period": 1, "tickets": [entry, other_entry], "multiplier": 1, "request_id":request, "seed_commitments":[plan["seed_commitment"]]}
        });
        assert_eq!(match_receipt(&proof, &receipt).unwrap(), "commitment_only");

        proof["player_seeds"] = json!([]);
        assert!(match_receipt(&proof, &receipt).is_err());
        proof["player_seeds"] = json!([seed]);
        proof["ticket"] =
            json!({"id": "ticket-a", "entry": entry, "multiplier": 1,"player_seed":seed});
        assert_eq!(match_receipt(&proof, &receipt).unwrap(), "terms_only");
        receipt["ticket_ids"] = json!(["ticket-b", "ticket-a"]);
        assert!(match_receipt(&proof, &receipt).is_err());
        receipt["ticket_ids"] = json!(["ticket-a", "ticket-b"]);
        assert_eq!(match_receipt(&proof, &receipt).unwrap(), "matched");
        proof["ticket"]["entry"] = other_entry;
        assert!(match_receipt(&proof, &receipt).is_err());
        proof["ticket"]["id"] = json!("ticket-b");
        assert_eq!(match_receipt(&proof, &receipt).unwrap(), "matched");
    }
    #[test]
    fn lottery_all_in_checks_the_multiplier_for_the_ticket_position() {
        let plan = json!({
            "period": 1,
            "beacon_round": 1,
            "game": "ssq",
            "protocol": crate::lottery::ARCHIVE_PROTOCOL,
        });
        let entry = json!({"red": [1, 2, 3, 4, 5, 6], "blue": [7]});
        let mut proof = json!({
            "kind": "lottery",
            "plan": plan,
            "ticket": {"id": "ticket-0", "entry": entry, "multiplier": 2}
        });
        let receipt = json!({
            "protocol": "bluffking-receipt-v1",
            "commitment": plan,
            "observed_at_ms": 1,
            "ticket_ids": (0..10).map(|i| format!("ticket-{i}")).collect::<Vec<_>>(),
            "terms": {"kind": "lottery", "period": 1, "tickets": vec![entry; 10],
                       "multiplier": 1, "all_in": true, "expected_balance": 22}
        });
        assert_eq!(match_receipt(&proof, &receipt).unwrap(), "matched");
        proof["ticket"]["id"] = json!("ticket-1");
        assert!(match_receipt(&proof, &receipt).is_err());
        proof["ticket"]["multiplier"] = json!(1);
        assert_eq!(match_receipt(&proof, &receipt).unwrap(), "matched");
        let mut capped = receipt;
        capped["terms"]["expected_balance"] = json!(150_000_000);
        proof["ticket"]["multiplier"] = json!(5_000_000);
        assert_eq!(match_receipt(&proof, &capped).unwrap(), "matched");
        proof["ticket"]["multiplier"] = json!(5_000_001);
        assert!(match_receipt(&proof, &capped).is_err());
    }
}
