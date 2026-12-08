use super::{ArtistRecord, VoteSide, VoteTarget};
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;

const RPC_URL: &str = "https://solsneywdlhvwbtghopw.supabase.co/rest/v1/rpc/";
/// Public client key of the SoundProof browser extension, meant to be shipped in clients.
const PUBLISHABLE_KEY: &str = "sb_publishable_dlFufI-1QXA4VJdGoMWxMw_ouWHyl3k";
/// SoundProof platform of music services, as opposed to "video" for YouTube channels.
const PLATFORM: &str = "music";
const TIMEOUT: Duration = Duration::from_secs(10);

/// Votes for one artist as the SoundProof server reports them right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveArtistStatus {
    pub human_votes: u64,
    pub ai_votes: u64,
    pub verified: bool,
    /// The vote the server attributes to this device. The server tells voters apart by their
    /// IP address, so it can change with the network.
    pub my_vote: Option<VoteSide>,
}

impl LiveArtistStatus {
    /// The database entry these votes stand for, under the target's id.
    pub fn to_record(&self, target: &VoteTarget) -> ArtistRecord {
        ArtistRecord {
            id: target.id.clone(),
            name: target.name.clone(),
            human_votes: self.human_votes,
            ai_votes: self.ai_votes,
            verified: self.verified,
            platform: Some(PLATFORM.to_owned()),
        }
    }
}

#[derive(Deserialize)]
struct StatusRow {
    out_human: i64,
    out_ai: i64,
    #[serde(default)]
    out_verified: bool,
    #[serde(default)]
    my_current_vote: Option<String>,
}

/// Reads the current votes of one artist. `Ok(None)` means the server has no entry for it.
pub async fn fetch_status(name: &str) -> Result<Option<LiveArtistStatus>, String> {
    let body = json!({
        "target_id": name,
        "platform_input": PLATFORM,
    });
    let response = post("get_artist_status", body).await?;
    parse_status(&response)
}

fn parse_status(body: &str) -> Result<Option<LiveArtistStatus>, String> {
    let rows: Vec<StatusRow> = serde_json::from_str(body)
        .map_err(|error| format!("malformed SoundProof status: {error}"))?;
    let Some(row) = rows.into_iter().next() else {
        return Ok(None);
    };
    let human_votes = u64::try_from(row.out_human)
        .map_err(|_| "SoundProof status had a negative human vote count".to_owned())?;
    let ai_votes = u64::try_from(row.out_ai)
        .map_err(|_| "SoundProof status had a negative AI vote count".to_owned())?;
    let my_vote = match row.my_current_vote.as_deref() {
        None => None,
        Some("human") => Some(VoteSide::Human),
        Some("ai") => Some(VoteSide::Ai),
        Some(other) => {
            return Err(format!("unknown SoundProof vote type: {other}"));
        }
    };
    Ok(Some(LiveArtistStatus {
        human_votes,
        ai_votes,
        verified: row.out_verified,
        my_vote,
    }))
}

/// Casts a vote. Voting again for the side already voted for removes the vote.
pub async fn vote(name: &str, side: VoteSide) -> Result<(), String> {
    let body = json!({
        "artist_id_input": name,
        "vote_type_input": side.api_value(),
        "platform_input": PLATFORM,
    });
    let response = post("handle_vote", body).await?;
    if response.trim() != "\"SUCCESS\"" {
        return Err(format!("SoundProof vote rejected: {}", response.trim()));
    }
    Ok(())
}

async fn post(function: &str, body: serde_json::Value) -> Result<String, String> {
    let client = Client::builder()
        .timeout(TIMEOUT)
        .user_agent(concat!("ytui/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| format!("could not create SoundProof HTTP client: {error}"))?;
    let response = client
        .post(format!("{RPC_URL}{function}"))
        .header("apikey", PUBLISHABLE_KEY)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|error| format!("SoundProof {function} request failed: {error}"))?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|error| format!("could not read SoundProof {function} response: {error}"))?;
    if !status.is_success() {
        return Err(format!(
            "SoundProof {function} failed: HTTP {status} {text}"
        ));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_status_row_with_vote() {
        let status: LiveArtistStatus = parse_status(
            r#"[{"out_human": 1, "out_ai": 3, "out_verified": false, "my_current_vote": "ai"}]"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(status.human_votes, 1);
        assert_eq!(status.ai_votes, 3);
        assert!(!status.verified);
        assert_eq!(status.my_vote, Some(VoteSide::Ai));
    }

    #[test]
    fn parses_status_row_without_vote_or_entry() {
        let status = parse_status(r#"[{"out_human": 0, "out_ai": 1, "my_current_vote": null}]"#)
            .unwrap()
            .unwrap();
        assert_eq!(status.my_vote, None);
        assert!(parse_status("[]").unwrap().is_none());
    }

    #[test]
    fn rejects_unknown_vote_type() {
        assert!(
            parse_status(r#"[{"out_human": 0, "out_ai": 1, "my_current_vote": "robot"}]"#).is_err()
        );
    }
}
