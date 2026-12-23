//! Skydive allowance reported by the account usage endpoint. A trial can have its
//! own allowance, separate from ordinary Codex usage.
use crate::auth::{self, Accounts};
use reqwest::StatusCode;
use serde_json::Value;
use std::fmt;
use tokio_util::sync::CancellationToken;

const USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage?source=skydive";

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Window {
    pub used: u8,
    pub label: &'static str,
}

impl Window {
    fn parse(data: &Value, fallback: &'static str) -> Option<Self> {
        let used = data["used_percent"].as_f64().filter(|used| *used >= 0.0)?;
        let label = if data["is_trial"].as_bool() == Some(true) {
            "Trial"
        } else {
            match data["limit_window_seconds"].as_u64() {
                Some(18_000) => "5 hours",
                Some(604_800) => "Weekly",
                _ => fallback,
            }
        };
        Some(Self {
            used: used.min(100.0).floor() as u8,
            label,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Usage {
    pub windows: Vec<Window>,
    pub reached: bool,
}

impl Usage {
    pub(crate) fn parse(data: &Value) -> Option<Self> {
        let limits = data
            .get("skydive_rate_limit")
            .filter(|limits| !limits.is_null())
            .unwrap_or(&data["rate_limit"]);
        let windows: Vec<_> = [
            ("primary_window", "Primary"),
            ("secondary_window", "Secondary"),
        ]
        .into_iter()
        .filter_map(|(key, fallback)| Window::parse(&limits[key], fallback))
        .collect();
        let reached = limits["limit_reached"].as_bool() == Some(true);
        (reached || !windows.is_empty()).then_some(Self { windows, reached })
    }
}

impl fmt::Display for Usage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut separator = "";
        for Window { used, label } in &self.windows {
            write!(f, "{separator}{label} {used}% used")?;
            separator = " · ";
        }
        if self.reached {
            write!(f, "{separator}Limit reached")?;
        }
        Ok(())
    }
}

/// Carries no response body or auth error, which could identify the account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    SignIn,
    RateLimited,
    Request,
    NotReported,
}

impl Failure {
    fn from_status(status: StatusCode) -> Option<Self> {
        match status {
            status if status.is_success() => None,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Some(Self::SignIn),
            StatusCode::TOO_MANY_REQUESTS => Some(Self::RateLimited),
            _ => Some(Self::Request),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::SignIn => "Sign-in unavailable",
            Self::RateLimited => "Too many requests, try again later",
            Self::Request => "Check failed",
            Self::NotReported => "No usage reported",
        })
    }
}

/// Fetch usage for the current profile in `accounts`.
///
/// Do not wrap this in a timeout or drop it early: resolving credentials may
/// rotate a refresh token, and stopping before it is saved loses the sign-in.
/// `cancel` only abandons the usage request. Each network step has its own timeout.
pub(crate) async fn fetch(
    accounts: &Accounts,
    cancel: &CancellationToken,
) -> Result<Usage, Failure> {
    let creds = auth::resolve_for(accounts)
        .await
        .map_err(|_| Failure::SignIn)?;
    let request = async {
        let response = creds
            .client()
            .map_err(|_| Failure::SignIn)?
            .get(USAGE_URL)
            .send()
            .await
            .map_err(|_| Failure::Request)?;
        if let Some(failure) = Failure::from_status(response.status()) {
            return Err(failure);
        }
        let data = response.json().await.map_err(|_| Failure::Request)?;
        Usage::parse(&data).ok_or(Failure::NotReported)
    };
    cancel
        .run_until_cancelled(request)
        .await
        .unwrap_or(Err(Failure::Request))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn skydive_allowance_takes_precedence_over_shared_usage() {
        let usage = Usage::parse(&json!({
            "rate_limit": {"primary_window": {"used_percent": 91}, "limit_reached": true},
            "skydive_rate_limit": {
                "primary_window": {"used_percent": 0, "is_trial": true},
                "secondary_window": {"used_percent": 73.9, "limit_window_seconds": 604_800},
            },
        }))
        .unwrap();
        assert_eq!(usage.to_string(), "Trial 0% used · Weekly 73% used");
        // An allowance without readings must not borrow the shared numbers.
        assert_eq!(
            Usage::parse(&json!({
                "rate_limit": {"primary_window": {"used_percent": 91}},
                "skydive_rate_limit": {},
            })),
            None
        );
    }

    #[test]
    fn missing_readings_are_not_zero_and_overage_is_exhausted() {
        let primary =
            |used| Usage::parse(&json!({"rate_limit": {"primary_window": {"used_percent": used}}}));
        for invalid in [json!(null), json!("12"), json!(-1)] {
            assert_eq!(primary(invalid), None);
        }
        assert_eq!(primary(json!(99.9)).unwrap().windows[0].used, 99);
        assert_eq!(primary(json!(103)).unwrap().windows[0].used, 100);
        assert_eq!(
            Usage::parse(&json!({"rate_limit": {"limit_reached": true}}))
                .unwrap()
                .to_string(),
            "Limit reached"
        );
    }

    #[test]
    fn http_failures_distinguish_sign_in_and_throttling() {
        for (status, failure) in [
            (200, None),
            (401, Some(Failure::SignIn)),
            (403, Some(Failure::SignIn)),
            (429, Some(Failure::RateLimited)),
            (302, Some(Failure::Request)),
            (503, Some(Failure::Request)),
        ] {
            let status = StatusCode::from_u16(status).unwrap();
            assert_eq!(Failure::from_status(status), failure);
        }
    }
}
