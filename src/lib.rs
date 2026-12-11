use lunar_lite::{SolarDate, solar_to_lunar};
use retry::delay::Exponential;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::{cell::Cell, time::Duration};
use time::OffsetDateTime;
use time_tz::{ToTimezone, timezones::find_by_name};
use wasm_bindgen::JsValue;
use worker::*;

const D1_BINDING: &str = "MARKETING_GDT";
const KV_BINDING: &str = "EMAR_BORING";
const GDT_API: &str = "https://api.e.qq.com/v3.0";
const CRON_LUNAR_BIRTHDAY: &str = "45 0 * * *";
const CRON_WECHAT_TOKEN: &str = "40 0/2 * * *";
const CRON_GDT_ADVERTISER: &str = "10 11 * * *";
const BATCH_SIZE: usize = 200;
const PAGE_SIZE: &str = "100";
const MAX_RETRIES: u32 = 3;
const MIN_INTERVAL_MS: i64 = 100;
const WECHAT_TOKEN_URL: &str = "https://qyapi.weixin.qq.com/cgi-bin/gettoken";
const WECHAT_MSG_URL: &str = "https://qyapi.weixin.qq.com/cgi-bin/message/send";

trait Ctx<T, E> {
    fn ctx<F: FnOnce(E) -> String>(self, f: F) -> Result<T>;
}

impl<T, E> Ctx<T, E> for std::result::Result<T, E> {
    fn ctx<F: FnOnce(E) -> String>(self, f: F) -> Result<T> {
        self.map_err(|e| Error::RustError(f(e)))
    }
}

async fn en_var(env: &Env, name: &str) -> Result<String> {
    env.kv(KV_BINDING)?
        .get(name)
        .text()
        .await?
        .ok_or_else(|| Error::RustError(format!("missing {name} in KV {KV_BINDING}")))
}

#[event(scheduled)]
pub async fn scheduled(evt: ScheduledEvent, env: Env, _ctx: ScheduleContext) {
    if let Err(err) = run(evt, env).await {
        console_error!("scheduled task failed: {err:?}");
    }
}

async fn run(evt: ScheduledEvent, env: Env) -> Result<()> {
    match evt.cron().as_str() {
        CRON_LUNAR_BIRTHDAY => lunar_birthday(evt.schedule(), env).await,
        CRON_WECHAT_TOKEN => wechat_token(env).await,
        CRON_GDT_ADVERTISER => gdt_advertiser(env).await,
        _ => Ok(()),
    }
}

async fn lunar_birthday(schedule_ms: f64, env: Env) -> Result<()> {
    let local = OffsetDateTime::from_unix_timestamp_nanos((schedule_ms as i64 * 1_000_000).into())
        .ctx(|e| format!("invalid scheduled time: {e}"))?
        .to_timezone(
            find_by_name("Asia/Shanghai")
                .into_iter()
                .next()
                .ok_or_else(|| Error::RustError("timezone Asia/Shanghai not found".to_string()))?,
        );
    let lunar = solar_to_lunar(SolarDate {
        year: local.year(),
        month: local.month() as u8,
        day: local.day() as u8,
    })
    .ctx(|e| format!("lunar conversion failed: {e:?}"))?;
    let content = match (lunar.month, lunar.day) {
        (9, 29) => "老婆的生日",
        (10, 3) => "我的生日",
        _ => {
            console_log!(
                "current lunar date is {}/{}/{}",
                lunar.year,
                lunar.month,
                lunar.day
            );
            return Ok(());
        }
    };
    wechat_msg(env, content).await
}

#[derive(Debug, Deserialize)]
struct WechatApiRes {
    errcode: i32,
    errmsg: Option<String>,
    access_token: Option<String>,
}

impl WechatApiRes {
    fn check(self, what: &str) -> Result<Self> {
        if self.errcode == 0 {
            Ok(self)
        } else {
            Err(Error::RustError(format!(
                "{what} failed: {:?}",
                self.errmsg
            )))
        }
    }
}

async fn wechat_token(env: Env) -> Result<()> {
    let db = env.d1(D1_BINDING)?;
    let corp_id = en_var(&env, "CORP_ID").await?;
    let corp_secret = en_var(&env, "CORP_SECRET").await?;
    let res: WechatApiRes = reqwest::Client::new()
        .get(WECHAT_TOKEN_URL)
        .query(&[("corpid", &corp_id), ("corpsecret", &corp_secret)])
        .send()
        .await
        .ctx(|e| format!("wechat token request failed: {e:?}"))?
        .json()
        .await
        .ctx(|e| format!("wechat token parse failed: {e:?}"))?;
    let res = res.check("wechat token")?;
    let token = res
        .access_token
        .ok_or_else(|| Error::RustError("missing access token".to_string()))?;
    let key = format!("wx_corp_{corp_id}");
    db.prepare("INSERT OR REPLACE INTO wechat_tokens (corp_id, token) VALUES (?1, ?2)")
        .bind_refs([&D1Type::Text(&key), &D1Type::Text(&token)])?
        .run()
        .await?;
    console_log!("refreshed token for {corp_id}");
    Ok(())
}

async fn wechat_msg(env: Env, content: &str) -> Result<()> {
    let db = env.d1(D1_BINDING)?;
    let key = format!("wx_corp_{}", en_var(&env, "CORP_ID").await?);
    let to_user = en_var(&env, "TO_USER").await?;
    let agent_id: i32 = en_var(&env, "AGENT_ID")
        .await?
        .parse::<i32>()
        .ctx(|e| e.to_string())?;
    let token: String = db
        .prepare("SELECT token FROM wechat_tokens WHERE corp_id = ?1")
        .bind_refs([&D1Type::Text(&key)])?
        .first::<String>(Some("token"))
        .await?
        .ok_or_else(|| Error::RustError(format!("no token in D1 for {key}")))?;
    let parsed: WechatApiRes = reqwest::Client::new()
        .post(WECHAT_MSG_URL)
        .query(&[("access_token", &token)])
        .json(&serde_json::json!({
            "touser": to_user,
            "msgtype": "text",
            "agentid": agent_id,
            "safe": 1,
            "text": { "content": content },
        }))
        .send()
        .await
        .ctx(|e| format!("wechat message request failed: {e:?}"))?
        .json()
        .await
        .ctx(|e| format!("wechat message parse failed: {e:?}"))?;
    let parsed = parsed.check("wechat message api")?;
    console_log!("wechat message result: {parsed:?}");
    Ok(())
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
    async fn wait(&self) {
        let now = Date::now().as_millis() as i64;
        let wait = (self.0.get() + MIN_INTERVAL_MS - now).max(0);
        self.0.set(now + wait);
        if wait > 0 {
            Delay::from(Duration::from_millis(wait as u64)).await;
        }
    }
}

async fn gdt_attempt<T: DeserializeOwned>(
    client: &reqwest::Client,
    limiter: &RateLimiter,
    token: &str,
    path: &str,
    base: &[(&'static str, String)],
) -> std::result::Result<T, String> {
    let mut buf = [0u8; 16];
    getrandom::fill(&mut buf).map_err(|e| format!("nonce failed: {e:?}"))?;
    let now = Date::now().as_millis();
    let mut query = vec![
        ("access_token", token.to_owned()),
        ("timestamp", (now / 1000).to_string()),
        ("nonce", format!("{:032x}", u128::from_be_bytes(buf))),
    ];
    query.extend(base.iter().cloned());
    limiter.wait().await;
    let res = client
        .get(format!("{GDT_API}{path}"))
        .query(&query)
        .send()
        .await
        .map_err(|e| format!("send request to {path} failed: {e:?}"))?;
    if !res.status().is_success() {
        return Err(format!(
            "http {}: {}",
            res.status(),
            res.text().await.unwrap_or_default()
        ));
    }
    let data: GdtRes<T> = res
        .json()
        .await
        .map_err(|e| format!("parse response from {path} failed: {e:?}"))?;
    if data.code.unwrap_or(-1) == 0 {
        return Ok(data.data);
    }
    let msg = [data.message, data.message_cn]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    Err(format!("code {:?}: {msg}", data.code.unwrap_or(-1)))
}

async fn gdt_get<T: DeserializeOwned>(
    client: &reqwest::Client,
    limiter: &RateLimiter,
    token: &str,
    path: &str,
    base: &[(&'static str, String)],
) -> Result<T> {
    let mut delays = Exponential::from_millis(1000).take((MAX_RETRIES - 1) as usize);
    let mut last = String::new();
    for attempt in 0..MAX_RETRIES {
        match gdt_attempt(client, limiter, token, path, base).await {
            Ok(data) => return Ok(data),
            Err(e) => last = e,
        }
        if attempt + 1 < MAX_RETRIES {
            if let Some(delay) = delays.next() {
                Delay::from(delay).await;
            }
        }
    }
    Err(Error::RustError(format!("gdt api failed: {last}")))
}

fn js_num(v: Option<i64>) -> JsValue {
    v.map_or(JsValue::NULL, |n| JsValue::from_f64(n as f64))
}

async fn flush(db: &D1Database, batch: &mut Vec<D1PreparedStatement>) -> Result<()> {
    if !batch.is_empty() {
        db.batch(std::mem::take(batch)).await?;
    }
    Ok(())
}

async fn gdt_advertiser(env: Env) -> Result<()> {
    let token = en_var(&env, "GDT_ACCESS_TOKEN").await?;
    console_log!("gdt_access_token loaded successfully");
    let client = reqwest::Client::builder()
        .build()
        .ctx(|e| format!("build http client failed: {e:?}"))?;
    let limiter = RateLimiter::default();
    let agencies: GdtData<GdtAgency> = gdt_get(
        &client,
        &limiter,
        &token,
        "/agency/get",
        &[
            ("fields", serde_json::json!(["account_id"]).to_string()),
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
    let stmt = db.prepare("INSERT INTO gdt_advertiser (account_id, daily_budget, agency_account_id, system_status) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(account_id) DO UPDATE SET daily_budget = excluded.daily_budget, agency_account_id = excluded.agency_account_id, system_status = excluded.system_status");
    let fields = serde_json::json!([
        "account_id",
        "daily_budget",
        "agency_account_id",
        "system_status"
    ])
    .to_string();
    let mut total = 0usize;
    let mut batch = Vec::new();
    for agency_id in agencies.list.into_iter().filter_map(|a| a.account_id) {
        let mut cursor: Option<i64> = None;
        loop {
            console_log!("fetching advertisers for agency {agency_id}, cursor={cursor:?}");
            let mut query = vec![
                ("fields", fields.clone()),
                ("pagination_mode", "PAGINATION_MODE_CURSOR".to_owned()),
                ("page_size", PAGE_SIZE.to_owned()),
                ("agency_id", agency_id.to_string()),
            ];
            query.extend(cursor.map(|c| ("cursor", c.to_string())));
            let page: GdtData<GdtAdv> =
                match gdt_get(&client, &limiter, &token, "/advertiser/get", &query).await {
                    Ok(page) => page,
                    Err(e) => {
                        console_error!(
                            "advertiser/get failed agency={agency_id} cursor={cursor:?}: {e:?}"
                        );
                        break;
                    }
                };
            for r in page.list {
                if let Some(id) = r.account_id {
                    let values = vec![
                        JsValue::from_f64(id as f64),
                        js_num(r.daily_budget),
                        js_num(r.agency_account_id),
                        JsValue::from_str(r.system_status.as_deref().unwrap_or("")),
                    ];
                    batch.push(stmt.clone().bind(&values)?);
                    total += 1;
                    if batch.len() == BATCH_SIZE {
                        flush(&db, &mut batch).await?;
                    }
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
    }
    flush(&db, &mut batch).await?;
    console_log!("synced {total} advertisers");
    Ok(())
}
