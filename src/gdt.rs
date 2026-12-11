use crate::{Ctx, D1_BINDING, en_var};
use retry::delay::Exponential;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::{cell::Cell, time::Duration};
use worker::wasm_bindgen::JsValue;
use worker::{
    D1Database, D1PreparedStatement, Date, Delay, Env, Error, Result, console_error, console_log,
};

const GDT_API: &str = "https://api.e.qq.com/v3.0";
const BATCH_SIZE: usize = 200;
const PAGE_SIZE: &str = "100";
const ADV_FIELDS: &[&str] = &[
    "account_id",
    "daily_budget",
    "agency_account_id",
    "system_status",
];
const MAX_RETRIES: u32 = 3;
const MIN_INTERVAL_MS: i64 = 100;
const SQL_ADV_TABLE: &str = "CREATE TABLE IF NOT EXISTS gdt_advertiser (account_id INTEGER PRIMARY KEY, daily_budget INTEGER, agency_account_id INTEGER, system_status TEXT)";
const SQL_ADV_UPSERT: &str = "INSERT INTO gdt_advertiser (account_id, daily_budget, agency_account_id, system_status) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(account_id) DO UPDATE SET daily_budget = excluded.daily_budget, agency_account_id = excluded.agency_account_id, system_status = excluded.system_status";

fn fields_json(fields: &[&str]) -> String {
    serde_json::json!(fields).to_string()
}

#[derive(Deserialize)]
struct GdtCursor {
    has_more: bool,
    cursor: Option<i64>,
}

#[derive(Deserialize, Debug, Default)]
struct GdtAgency {
    account_id: Option<i64>,
}

#[derive(Deserialize, Default)]
struct GdtAdv {
    account_id: Option<i64>,
    daily_budget: Option<i64>,
    agency_account_id: Option<i64>,
    system_status: Option<String>,
}

#[allow(clippy::cast_precision_loss)]
fn js_num(v: Option<i64>) -> JsValue {
    v.map_or(JsValue::NULL, |n| JsValue::from_f64(n as f64))
}

impl GdtAdv {
    fn values(&self) -> Vec<JsValue> {
        vec![
            js_num(self.account_id),
            js_num(self.daily_budget),
            js_num(self.agency_account_id),
            JsValue::from_str(self.system_status.as_deref().unwrap_or("")),
        ]
    }
}

#[derive(Deserialize)]
struct GdtRes<T> {
    code: Option<i64>,
    message: Option<String>,
    message_cn: Option<String>,
    data: T,
}

#[derive(Deserialize)]
struct GdtData<T> {
    #[serde(default)]
    list: Vec<T>,
    cursor_page_info: Option<GdtCursor>,
}

#[derive(Default)]
struct RateLimiter(Cell<i64>);

impl RateLimiter {
    #[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]
    async fn wait(&self) {
        let now = Date::now().as_millis() as i64;
        let slot = now.max(self.0.get());
        self.0.set(slot + MIN_INTERVAL_MS);
        if slot > now {
            Delay::from(Duration::from_millis((slot - now) as u64)).await;
        }
    }
}

type Query<'a> = &'a [(&'static str, String)];

struct GdtClient {
    http: reqwest::Client,
    limiter: RateLimiter,
    token: String,
}

impl GdtClient {
    fn new(token: String) -> Result<Self> {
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
        Err(Error::RustError(format!("code {code:?}: {msg}")))
    }

    async fn get<T: DeserializeOwned>(&self, path: &str, base: Query<'_>) -> Result<T> {
        let mut delays = Exponential::from_millis(1000).take((MAX_RETRIES - 1) as usize);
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

struct AdvertiserSync<'a> {
    gdt: &'a GdtClient,
    db: &'a D1Database,
    stmt: &'a D1PreparedStatement,
    fields: String,
    batch: Vec<D1PreparedStatement>,
    total: usize,
}

impl<'a> AdvertiserSync<'a> {
    fn new(gdt: &'a GdtClient, db: &'a D1Database, stmt: &'a D1PreparedStatement) -> Self {
        Self {
            gdt,
            db,
            stmt,
            fields: fields_json(ADV_FIELDS),
            batch: Vec::new(),
            total: 0,
        }
    }

    async fn flush(&mut self) -> Result<()> {
        if !self.batch.is_empty() {
            self.db.batch(std::mem::take(&mut self.batch)).await?;
        }
        Ok(())
    }

    async fn finish(mut self) -> Result<()> {
        self.flush().await?;
        console_log!("synced {} advertisers", self.total);
        Ok(())
    }

    async fn run_agency(&mut self, agency_id: i64) -> Result<()> {
        let mut cursor: Option<i64> = None;
        let base = vec![
            ("fields", self.fields.clone()),
            ("pagination_mode", "PAGINATION_MODE_CURSOR".to_owned()),
            ("page_size", PAGE_SIZE.to_owned()),
            ("agency_id", agency_id.to_string()),
        ];
        loop {
            console_log!("fetching advertisers for agency {agency_id}, cursor={cursor:?}");
            let mut query = base.clone();
            query.extend(cursor.map(|c| ("cursor", c.to_string())));
            let page: GdtData<GdtAdv> = match self.gdt.get("/advertiser/get", &query).await {
                Ok(page) => page,
                Err(e) => {
                    console_error!(
                        "advertiser/get failed agency={agency_id} cursor={cursor:?}: {e:?}"
                    );
                    break;
                }
            };
            for r in page.list.into_iter().filter(|r| r.account_id.is_some()) {
                self.batch.push(self.stmt.clone().bind(&r.values())?);
                self.total += 1;
                if self.batch.len() == BATCH_SIZE {
                    self.flush().await?;
                }
            }
            cursor = page
                .cursor_page_info
                .filter(|c| c.has_more)
                .and_then(|c| c.cursor);
            if cursor.is_none() {
                break;
            }
        }
        Ok(())
    }
}

pub(crate) async fn gdt_advertiser(env: Env) -> Result<()> {
    let gdt = GdtClient::new(en_var(&env, "GDT_ACCESS_TOKEN").await?)?;
    console_log!("gdt_access_token loaded successfully");
    let agencies: GdtData<GdtAgency> = gdt
        .get(
            "/agency/get",
            &[
                ("fields", fields_json(&["account_id"])),
                ("page", "1".to_owned()),
                ("page_size", PAGE_SIZE.to_owned()),
            ],
        )
        .await?;
    console_log!(
        "gdt agencies fetched: count={}, agencies={:?}",
        agencies.list.len(),
        agencies.list
    );
    let db = env.d1(D1_BINDING)?;
    db.prepare(SQL_ADV_TABLE).run().await?;
    let stmt = db.prepare(SQL_ADV_UPSERT);
    let mut sync = AdvertiserSync::new(&gdt, &db, &stmt);
    for agency_id in agencies.list.into_iter().filter_map(|a| a.account_id) {
        sync.run_agency(agency_id).await?;
    }
    sync.finish().await
}
