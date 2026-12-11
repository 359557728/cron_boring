use crate::{Ctx, wechat::wechat_msg};
use lunar_lite::{SolarDate, solar_to_lunar};
use time::OffsetDateTime;
use time_tz::{ToTimezone, timezones::find_by_name};
use worker::{Env, Error, Result, console_log};

fn birthday(month: u8, day: u8) -> Option<&'static str> {
    match (month, day) {
        (9, 29) => Some("老婆的生日"),
        (10, 3) => Some("我的生日"),
        _ => None,
    }
}

#[allow(clippy::cast_possible_truncation)]
pub(crate) async fn lunar_birthday(schedule_ms: f64, env: Env) -> Result<()> {
    let local = OffsetDateTime::from_unix_timestamp_nanos((schedule_ms as i64 * 1_000_000).into())
        .ctx("invalid scheduled time")?
        .to_timezone(
            find_by_name("Asia/Shanghai")
                .first()
                .copied()
                .ok_or_else(|| Error::RustError("timezone Asia/Shanghai not found".to_string()))?,
        );
    let lunar = solar_to_lunar(SolarDate {
        year: local.year(),
        month: local.month() as u8,
        day: local.day() as u8,
    })
    .ctx("lunar conversion failed")?;
    let Some(content) = birthday(lunar.month, lunar.day) else {
        console_log!(
            "current lunar date is {}/{}/{}",
            lunar.year,
            lunar.month,
            lunar.day
        );
        return Ok(());
    };
    wechat_msg(env, content).await
}
