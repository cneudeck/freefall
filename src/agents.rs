//! Coding agents reported by a locally configured helper command.
use std::{collections::HashMap, future::Future, time::Duration};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use tokio::sync::Notify;

const MAX_OUTPUT: usize = 256 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);
const BUSY_INTERVAL: Duration = Duration::from_secs(10);
const IDLE_INTERVAL: Duration = Duration::from_secs(60);

/// Ordered by how much the agent needs the user.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum AgentState {
    Waiting,
    Running,
    Failed,
    Done,
}

impl AgentState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Waiting => "Needs you",
            Self::Running => "Running",
            Self::Failed => "Failed",
            Self::Done => "Finished",
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Agent {
    pub id: String,
    pub project: String,
    pub title: String,
    pub agent: String,
    pub state: AgentState,
    pub link: Option<String>,
}

pub fn validate(argv: &[String]) -> Result<()> {
    ensure!(
        argv.first().is_some_and(|s| !s.trim().is_empty())
            && argv.iter().all(|s| !s.contains('\0')),
        "Missing or invalid agents command"
    );
    Ok(())
}

async fn list(argv: &[String]) -> Result<Vec<Agent>> {
    let (data, truncated) = crate::actions::run_command(argv, None, TIMEOUT, MAX_OUTPUT).await?;
    ensure!(!truncated, "Too many agents");
    let mut agents: Vec<Agent> =
        serde_json::from_slice(&data).context("Unexpected agents output")?;
    // The helper lists the newest first, and a stable sort keeps that within each state.
    agents.sort_by_key(|agent| agent.state);
    Ok(agents)
}

/// Agents that stopped or now need the user since the last reading.
pub fn changes<'a>(before: &[Agent], after: &'a [Agent]) -> Vec<&'a Agent> {
    let before: HashMap<_, _> = before.iter().map(|a| (a.id.as_str(), a.state)).collect();
    after
        .iter()
        .filter(|a| {
            a.state != AgentState::Running
                && match before.get(a.id.as_str()) {
                    Some(AgentState::Running) | None => true,
                    // Answering a question can finish between two readings.
                    Some(AgentState::Waiting) => a.state != AgentState::Waiting,
                    Some(_) => false,
                }
        })
        .collect()
}

/// Poll until dropped, sooner while an agent is busy or when `refresh` is notified.
pub async fn watch<F: Future<Output = ()>>(
    argv: Vec<String>,
    refresh: &Notify,
    mut report: impl FnMut(Result<Vec<Agent>, String>) -> F,
) {
    loop {
        let result = list(&argv).await.map_err(|e| format!("{e:#}"));
        let busy = result
            .as_ref()
            .is_ok_and(|agents| agents.iter().any(|a| a.state < AgentState::Failed));
        report(result).await;
        let _ = tokio::time::timeout(
            if busy { BUSY_INTERVAL } else { IDLE_INTERVAL },
            refresh.notified(),
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &str, state: AgentState) -> Agent {
        Agent {
            id: id.into(),
            project: "App".into(),
            title: "private".into(),
            agent: "codex".into(),
            state,
            link: None,
        }
    }

    #[test]
    fn only_agents_that_stopped_or_need_the_user_are_reported() {
        use AgentState::*;
        let before = [
            agent("finished", Running),
            agent("asks", Running),
            agent("answered", Waiting),
            agent("still-asks", Waiting),
            agent("old", Done),
            agent("resumed", Done),
            agent("gone", Running),
        ];
        let after = [
            agent("finished", Done),
            agent("asks", Waiting),
            agent("answered", Failed),
            agent("still-asks", Waiting),
            agent("old", Done),
            agent("resumed", Running),
            agent("quick", Done),
            agent("new", Running),
        ];
        let ids: Vec<_> = changes(&before, &after)
            .iter()
            .map(|a| a.id.as_str())
            .collect();
        assert_eq!(ids, ["finished", "asks", "answered", "quick"]);
    }
}
