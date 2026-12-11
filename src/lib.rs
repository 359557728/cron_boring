mod gdt;
mod lunar;
mod wechat;

use worker::{Env, Error, Result, ScheduleContext, ScheduledEvent, console_error, event};

pub(crate) const D1_BINDING: &str = "MARKETING_GDT";
const KV_BINDING: &str = "EMAR_BORING";
const CRON_LUNAR_BIRTHDAY: &str = "45 0 * * *";
const CRON_WECHAT_TOKEN: &str = "40 0/2 * * *";
const CRON_GDT_ADVERTISER: &str = "45 */2 * * *";

pub(crate) trait Ctx<T, E> {
    fn ctx(self, what: &str) -> Result<T>;
}

impl<T, E: std::fmt::Debug> Ctx<T, E> for std::result::Result<T, E> {
    fn ctx(self, what: &str) -> Result<T> {
        self.map_err(|e| Error::RustError(format!("{what}: {e:?}")))
    }
}

pub(crate) async fn en_var(env: &Env, name: &str) -> Result<String> {
    env.kv(KV_BINDING)?
        .get(name)
        .text()
        .await?
        .ok_or_else(|| Error::RustError(format!("missing {name} in KV {KV_BINDING}")))
}

pub(crate) async fn corp_id(env: &Env) -> Result<String> {
    en_var(env, "CORP_ID").await
}

#[event(scheduled)]
pub async fn scheduled(evt: ScheduledEvent, env: Env, _ctx: ScheduleContext) {
    let result = match evt.cron().as_str() {
        CRON_LUNAR_BIRTHDAY => lunar::lunar_birthday(evt.schedule(), env).await,
        CRON_WECHAT_TOKEN => wechat::wechat_token(env).await,
        CRON_GDT_ADVERTISER => gdt::gdt_advertiser(env).await,
        _ => Ok(()),
    };
    if let Err(err) = result {
        console_error!("scheduled task failed: {err:?}");
    }
}
