use lunar_lite::{SolarDate, solar_to_lunar};
use retry::delay::Exponential;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::time::Duration;
use time::OffsetDateTime;
use time_tz::{ToTimezone, timezones::find_by_name};
use wasm_bindgen::JsValue;
use worker::*;

const D1_BINDING: &str = "MARKETING_GDT";
const KV_BINDING: &str = "EMAR_BORING";
const GDT_API: &str = "https://api.e.qq.com/v3.0";

const CRON_LUNAR_BIRTHDAY: &str = "45 0 * * *";
const CRON_WECHAT_TOKEN: &str = "40 0/2 * * *";
const CRON_GDT_ADVERTISER: &str = "30 10 * * *";

const BATCH_SIZE: usize = 200;
const PAGE_SIZE: &str = "100";
const MAX_RETRIES: u32 = 3;

const WECHAT_TOKEN_URL: &str = "https://qyapi.weixin.qq.com/cgi-bin/gettoken";
const WECHAT_MSG_URL: &str = "https://qyapi.weixin.qq.com/cgi-bin/message/send";

#[derive(Debug, Deserialize)]
struct WechatApiRes {
    errcode: i32,
    errmsg: Option<String>,
    access_token: Option<String>,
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

async fn en_var(env: &Env, name: &str) -> Result<String> {
    env.kv(KV_BINDING)?
        .get(name)
        .text()
        .await?
        .ok_or_else(|| Error::RustError(format!("missing {name} in KV {KV_BINDING}")))
}

async fn lunar_birthday(schedule_ms: f64, env: Env) -> Result<()> {
    let local = OffsetDateTime::from_unix_timestamp_nanos((schedule_ms as i64 * 1_000_000).into())
        .map_err(|e| Error::RustError(format!("invalid scheduled time: {e}")))?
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
    .map_err(|e| Error::RustError(format!("lunar conversion failed: {e:?}")))?;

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

async fn wechat_token(env: Env) -> Result<()> {
    let db = env.d1(D1_BINDING)?;
    let client = reqwest::Client::new();
    let corp_id = en_var(&env, "CORP_ID").await?;
    let corp_secret = en_var(&env, "CORP_SECRET").await?;

    let res: WechatApiRes = client
        .get(WECHAT_TOKEN_URL)
        .query(&[("corpid", &corp_id), ("corpsecret", &corp_secret)])
        .send()
        .await
        .map_err(|e: reqwest::Error| Error::RustError(e.to_string()))?
        .json()
        .await
        .map_err(|e: reqwest::Error| Error::RustError(e.to_string()))?;

    if res.errcode != 0 {
        return Err(Error::RustError(format!(
            "wechat token error: {:?}",
            res.errmsg
        )));
    }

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
    let corp_id = en_var(&env, "CORP_ID").await?;
    let key = format!("wx_corp_{corp_id}");
    let to_user = en_var(&env, "TO_USER").await?;
    let agent_id: i32 = en_var(&env, "AGENT_ID")
        .await?
        .parse::<i32>()
        .map_err(|e: std::num::ParseIntError| Error::RustError(e.to_string()))?;

    let token: String = db
        .prepare("SELECT token FROM wechat_tokens WHERE corp_id = ?1")
        .bind_refs([&D1Type::Text(&key)])?
        .first::<String>(Some("token"))
        .await?
        .ok_or_else(|| Error::RustError(format!("no token in D1 for {key}")))?;

    let client = reqwest::Client::new();
    let res = client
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
        .map_err(|e: reqwest::Error| {
            Error::RustError(format!("wechat message request failed: {e}"))
        })?;

    let parsed: WechatApiRes = res.json().await.map_err(|e: reqwest::Error| {
        Error::RustError(format!("wechat message parse failed: {e}"))
    })?;

    if parsed.errcode != 0 {
        return Err(Error::RustError(format!(
            "wechat message api error: {:?}",
            parsed.errmsg
        )));
    }

    console_log!("wechat message result: {parsed:?}");
    Ok(())
}

#[derive(Deserialize)]
struct GdtCursor {
    has_more: bool,
    cursor: Option<i64>,
}

#[derive(Deserialize, Debug)]
struct GdtAgency {
    account_id: Option<i64>,
}

#[derive(Deserialize)]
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
    list: Option<Vec<T>>,
    cursor_page_info: Option<GdtCursor>,
}

async fn gdt_get<T: DeserializeOwned>(
    client: &reqwest::Client,
    token: &str,
    path: &str,
    base: Vec<(&'static str, String)>,
) -> Result<T> {
    let mut delays = Exponential::from_millis(1000).take(2);
    let mut last = String::new();

    for _ in 0..MAX_RETRIES {
        let mut buf = [0u8; 16];
        getrandom::fill(&mut buf).map_err(|e| e.to_string())?;
        let now = Date::now().as_millis();
        let mut query = vec![
            ("access_token", token.to_owned()),
            ("timestamp", (now / 1000).to_string()),
            ("nonce", format!("{:032x}", u128::from_be_bytes(buf))),
        ];
        query.extend(base.iter().cloned());

        let res = client
            .get(format!("{GDT_API}{path}"))
            .query(&query)
            .send()
            .await
            .map_err(|e| Error::RustError(format!("send request to {path} failed: {e}")))?;

        if !res.status().is_success() {
            last = format!(
                "http {}: {}",
                res.status(),
                res.text().await.unwrap_or_default()
            );
        } else {
            let data: GdtRes<T> = res.json().await.map_err(|e| e.to_string())?;
            if data.code.unwrap_or(-1) == 0 {
                return Ok(data.data);
            }
            let msg = [data.message, data.message_cn]
                .into_iter()
                .flatten()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            last = format!("code {:?}: {msg}", data.code.unwrap_or(-1));
        }

        if let Some(delay) = delays.next() {
            Delay::from(delay).await;
        }
    }

    Err(Error::RustError(format!("gdt api failed: {last}")))
}

async fn gdt_advertiser(env: Env) -> Result<()> {
    let token = en_var(&env, "GDT_ACCESS_TOKEN").await?;
    console_log!("gdt_access_token loaded successfully");

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| Error::RustError(format!("build http client failed: {e}")))?;
    let agencies: GdtData<GdtAgency> = gdt_get(
        &client,
        &token,
        "/agency/get",
        vec![
            ("fields", serde_json::json!(["account_id"]).to_string()),
            ("page", "1".to_owned()),
            ("page_size", PAGE_SIZE.to_owned()),
        ],
    )
    .await?;

    console_log!(
        "gdt agencies fetched: count={}, agencies={:?}",
        agencies.list.as_ref().map_or(0, |l| l.len()),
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

    for agency in agencies.list.unwrap_or_default() {
        let Some(agency_id) = agency.account_id else {
            continue;
        };
        let mut cursor: Option<i64> = None;
        loop {
            Delay::from(Duration::from_millis(500)).await;
            console_log!(
                "fetching advertisers for agency {agency_id}, cursor={:?}",
                cursor
            );
            let mut query = vec![
                ("fields", fields.clone()),
                ("pagination_mode", "PAGINATION_MODE_CURSOR".to_owned()),
                ("page_size", PAGE_SIZE.to_owned()),
                ("agency_id", agency_id.to_string()),
            ];
            if let Some(c) = cursor {
                query.push(("cursor", c.to_string()));
            }

            let page: GdtData<GdtAdv> = gdt_get(&client, &token, "/advertiser/get", query).await?;

            for r in page.list.unwrap_or_default() {
                if let Some(id) = r.account_id {
                    let values: Vec<JsValue> = vec![
                        JsValue::from_f64(id as f64),
                        JsValue::from_f64(r.daily_budget.unwrap_or(0) as f64),
                        JsValue::from_f64(r.agency_account_id.unwrap_or(0) as f64),
                        JsValue::from_str(r.system_status.as_deref().unwrap_or("")),
                    ];
                    batch.push(stmt.clone().bind(&values)?);
                    total += 1;
                    if batch.len() == BATCH_SIZE {
                        db.batch(std::mem::take(&mut batch)).await?;
                    }
                }
            }

            match page.cursor_page_info {
                Some(c) if c.has_more => cursor = c.cursor,
                _ => break,
            }
        }
    }

    if !batch.is_empty() {
        db.batch(batch).await?;
    }
    console_log!("synced {total} advertisers");
    Ok(())
}
