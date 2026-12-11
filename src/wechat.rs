use crate::{Ctx, D1_BINDING, corp_id, en_var};
use serde::Deserialize;
use worker::{D1Type, Env, Error, Result, console_log};

const WECHAT_TOKEN_URL: &str = "https://qyapi.weixin.qq.com/cgi-bin/gettoken";
const WECHAT_MSG_URL: &str = "https://qyapi.weixin.qq.com/cgi-bin/message/send";
const SQL_TOKEN_UPSERT: &str =
    "INSERT OR REPLACE INTO wechat_tokens (corp_id, token) VALUES (?1, ?2)";
const SQL_TOKEN_SELECT: &str = "SELECT token FROM wechat_tokens WHERE corp_id = ?1";

fn corp_key(id: &str) -> String {
    format!("wx_corp_{id}")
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

async fn wechat_call(req: reqwest::RequestBuilder, what: &str) -> Result<WechatApiRes> {
    let res = req.send().await.ctx(what)?;
    let res: WechatApiRes = res.json().await.ctx(what)?;
    res.check(what)
}

pub(crate) async fn wechat_token(env: Env) -> Result<()> {
    let db = env.d1(D1_BINDING)?;
    let corp_id = corp_id(&env).await?;
    let corp_secret = en_var(&env, "CORP_SECRET").await?;
    let res = wechat_call(
        reqwest::Client::new()
            .get(WECHAT_TOKEN_URL)
            .query(&[("corpid", &corp_id), ("corpsecret", &corp_secret)]),
        "wechat token",
    )
    .await?;
    let token = res
        .access_token
        .ok_or_else(|| Error::RustError("missing access token".to_string()))?;
    let key = corp_key(&corp_id);
    db.prepare(SQL_TOKEN_UPSERT)
        .bind_refs([&D1Type::Text(&key), &D1Type::Text(&token)])?
        .run()
        .await?;
    console_log!("refreshed token for {corp_id}");
    Ok(())
}

pub(crate) async fn wechat_msg(env: Env, content: &str) -> Result<()> {
    let db = env.d1(D1_BINDING)?;
    let key = corp_key(&corp_id(&env).await?);
    let to_user = en_var(&env, "TO_USER").await?;
    let agent_id: i32 = en_var(&env, "AGENT_ID")
        .await?
        .parse::<i32>()
        .ctx("AGENT_ID")?;
    let token: String = db
        .prepare(SQL_TOKEN_SELECT)
        .bind_refs([&D1Type::Text(&key)])?
        .first::<String>(Some("token"))
        .await?
        .ok_or_else(|| Error::RustError(format!("no token in D1 for {key}")))?;
    let parsed = wechat_call(
        reqwest::Client::new()
            .post(WECHAT_MSG_URL)
            .query(&[("access_token", &token)])
            .json(&serde_json::json!({
                "touser": to_user,
                "msgtype": "text",
                "agentid": agent_id,
                "safe": 1,
                "text": { "content": content },
            })),
        "wechat message api",
    )
    .await?;
    console_log!("wechat message result: {parsed:?}");
    Ok(())
}
