use super::types::GdtRes;
use crate::Ctx;
use retry::delay::Exponential;
use serde::de::DeserializeOwned;
use std::{cell::Cell, time::Duration};
use worker::{Date, Delay, Error, Result};

const GDT_API: &str = "https://api.e.qq.com/v3.0";

const MAX_RETRIES: usize = 3;
const MIN_INTERVAL_MS: u64 = 100;

pub(crate) fn fields_json(fields: &[&str]) -> String {
    serde_json::json!(fields).to_string()
}

#[derive(Default)]
struct RateLimiter(Cell<u64>);

impl RateLimiter {
    async fn wait(&self) {
        let now = Date::now().as_millis();
        let slot = now.max(self.0.get());
        self.0.set(slot + MIN_INTERVAL_MS);
        if slot > now {
            Delay::from(Duration::from_millis(slot - now)).await;
        }
    }
}

type Query<'a> = &'a [(&'static str, String)];

pub(crate) struct GdtClient {
    http: reqwest::Client,
    limiter: RateLimiter,
    token: String,
}

impl GdtClient {
    pub(crate) fn new(token: String) -> Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .build()
                .ctx("build http client failed")?,
            limiter: RateLimiter::default(),
            token,
        })
    }

    async fn attempt<T: DeserializeOwned>(&self, path: &str, base: Query<'_>) -> Result<T> {
        self.limiter.wait().await;
        let mut buf = [0u8; 16];
        getrandom::fill(&mut buf).ctx("nonce failed")?;
        let now = Date::now().as_millis();
        let mut query = vec![
            ("access_token", self.token.clone()),
            ("timestamp", (now / 1000).to_string()),
            ("nonce", format!("{:032x}", u128::from_be_bytes(buf))),
        ];
        query.extend(base.iter().cloned());
        let res = self
            .http
            .get(format!("{GDT_API}{path}"))
            .query(&query)
            .send()
            .await
            .ctx(&format!("send request to {path} failed"))?;
        if !res.status().is_success() {
            return Err(Error::RustError(format!(
                "http {}: {}",
                res.status(),
                res.text().await.unwrap_or_default()
            )));
        }
        let data: GdtRes<T> = res
            .json()
            .await
            .ctx(&format!("parse response from {path} failed"))?;
        let code = data.code.unwrap_or(-1);
        if code == 0 {
            return Ok(data.data);
        }
        let msg = [data.message, data.message_cn]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        Err(Error::RustError(format!("code {code}: {msg}")))
    }

    pub(crate) async fn get<T: DeserializeOwned>(&self, path: &str, base: Query<'_>) -> Result<T> {
        let mut delays = Exponential::from_millis(1000).take(MAX_RETRIES - 1);
        let mut last = String::new();
        for _ in 0..MAX_RETRIES {
            match self.attempt(path, base).await {
                Ok(data) => return Ok(data),
                Err(e) => last = e.to_string(),
            }
            if let Some(delay) = delays.next() {
                Delay::from(delay).await;
            }
        }
        Err(Error::RustError(format!("gdt api failed {path}: {last}")))
    }
}
