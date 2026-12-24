//! The POST of a usage read with the sign-in of the user: `fetch(url, { method: "POST", headers: { Authorization:
//! "Bearer …", "Content-Type": "application/json" }, body })` of `antigravity-usage.ts` and `cursor-usage.ts`.

use crate::kimi::{FETCH_FAILED, FETCH_TERMINATED, FETCH_TIMED_OUT, HttpReply};
use serde_json::Value;
use std::time::Duration;

/// The body of the answer is read only for a 2xx status. `Err` is the failure text.
pub trait UsagePost: Send + Sync {
    fn post(&self, url: &str, bearer: &str, user_agent: &str, body: &Value, timeout: Duration) -> Result<HttpReply, String>;
}

/// `fetch` of Node names itself so.
pub const NODE_USER_AGENT: &str = "node";

/// [`UsagePost`] over the network.
#[derive(Debug, Default, Clone, Copy)]
pub struct FetchPost;

impl UsagePost for FetchPost {
    fn post(&self, url: &str, bearer: &str, user_agent: &str, body: &Value, timeout: Duration) -> Result<HttpReply, String> {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .tls_config(codebot_tls::for_ureq())
            .max_redirects(0)
            .proxy(None)
            .timeout_global(Some(timeout))
            .user_agent(user_agent)
            .build();
        let failure = |error: ureq::Error, other: &str| {
            if matches!(error, ureq::Error::Timeout(_)) { FETCH_TIMED_OUT.to_owned() } else { other.to_owned() }
        };
        let mut response = ureq::Agent::new_with_config(config)
            .post(url)
            .header("Authorization", &format!("Bearer {bearer}"))
            .header("Content-Type", "application/json")
            .send(body.to_string())
            .map_err(|error| failure(error, FETCH_FAILED))?;
        let status = response.status().as_u16();
        let body = if (200..300).contains(&status) {
            response.body_mut().with_config().limit(u64::MAX).read_to_vec().map_err(|error| failure(error, FETCH_TERMINATED))
        } else {
            Ok(Vec::new())
        };
        Ok(HttpReply { status, body })
    }
}
