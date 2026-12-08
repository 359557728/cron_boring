use lunar_lite::{SolarDate, solar_to_lunar};
use serde::Deserialize;
use time::OffsetDateTime;
use time_tz::{OffsetDateTimeExt, timezones::find_by_name};
use worker::D1Type;
use worker::*;

const WECHAT_ACCESS_TOKEN_URL: &str = "https://qyapi.weixin.qq.com/cgi-bin/gettoken";
const WECHAT_APP_MESSAGE_SEND_URL: &str = "https://qyapi.weixin.qq.com/cgi-bin/message/send";
const D1_BINDING: &str = "WECHAT_TOKEN_DB";
const CORP_ID: &str = "wx805fc9f4c3ee8ffa";
const CORP_SECRET: &str = "5grOLvWwfzgixKfxHxhJs_yJhGfar262APsip_9UoL8";
const TO_USER: &str = "101140";
const AGENT_ID: i32 = 1000004;

const CRON_LUNAR_BIRTHDAY: &str = "45 0 * * *";
const CRON_WECHAT_TOKEN: &str = "40 0/2 * * *";

#[derive(Debug, Deserialize)]
struct WechatApiRes {
    errcode: i32,
    errmsg: Option<String>,
    access_token: Option<String>,
}

fn corp_key() -> String {
    format!("wx_corp_{CORP_ID}")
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
        _ => Ok(()),
    }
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

    let res: WechatApiRes = client
        .get(WECHAT_ACCESS_TOKEN_URL)
        .query(&[("corpid", CORP_ID), ("corpsecret", CORP_SECRET)])
        .send()
        .await
        .map_err(|e| Error::RustError(e.to_string()))?
        .json()
        .await
        .map_err(|e| Error::RustError(e.to_string()))?;

    if res.errcode != 0 {
        return Err(Error::RustError(format!(
            "wechat token error: {:?}",
            res.errmsg
        )));
    }

    let token = res
        .access_token
        .ok_or_else(|| Error::RustError("missing access token".to_string()))?;
    let key = corp_key();

    db.prepare("INSERT OR REPLACE INTO wechat_tokens (corp_id, token) VALUES (?1, ?2)")
        .bind_refs([&D1Type::Text(&key), &D1Type::Text(&token)])?
        .run()
        .await?;

    console_log!("refreshed token for {CORP_ID}");

    Ok(())
}

async fn wechat_msg(env: Env, content: &str) -> Result<()> {
    let db = env.d1(D1_BINDING)?;
    let key = corp_key();

    let token: String = db
        .prepare("SELECT token FROM wechat_tokens WHERE corp_id = ?1")
        .bind_refs([&D1Type::Text(&key)])?
        .first::<String>(Some("token"))
        .await?
        .ok_or_else(|| Error::RustError(format!("no token in D1 for {key}")))?;

    let client = reqwest::Client::new();
    let res = client
        .post(WECHAT_APP_MESSAGE_SEND_URL)
        .query(&[("access_token", &token)])
        .json(&serde_json::json!({
            "touser": TO_USER,
            "msgtype": "text",
            "agentid": AGENT_ID,
            "safe": 1,
            "text": { "content": content },
        }))
        .send()
        .await
        .map_err(|e| Error::RustError(format!("wechat message request failed: {e}")))?;

    let parsed: WechatApiRes = res
        .json()
        .await
        .map_err(|e| Error::RustError(format!("wechat message parse failed: {e}")))?;

    if parsed.errcode != 0 {
        return Err(Error::RustError(format!(
            "wechat message api error: {:?}",
            parsed.errmsg
        )));
    }

    console_log!("wechat message result: {parsed:?}");

    Ok(())
}
