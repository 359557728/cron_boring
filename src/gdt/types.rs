use serde::{Deserialize, Serialize};
use worker::D1Type;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AdvertiserJob {
    pub(crate) agency_id: i64,
    pub(crate) cursor: Option<i64>,
}

#[derive(Deserialize)]
pub(crate) struct GdtCursor {
    pub(crate) has_more: bool,
    pub(crate) cursor: Option<i64>,
}

#[derive(Deserialize, Debug, Default)]
pub(crate) struct GdtAgency {
    pub(crate) account_id: Option<i64>,
}

#[derive(Deserialize, Default)]
pub(crate) struct GdtAdv {
    pub(crate) account_id: Option<i64>,
    daily_budget: Option<i64>,
    agency_account_id: Option<i64>,
    system_status: Option<String>,
}

impl GdtAdv {
    pub(crate) fn d1(&self) -> Vec<D1Type<'_>> {
        fn num(v: Option<i64>) -> D1Type<'static> {
            v.map_or(D1Type::Null, |n| D1Type::Real(n as f64))
        }
        vec![
            num(self.account_id),
            num(self.daily_budget),
            num(self.agency_account_id),
            D1Type::Text(self.system_status.as_deref().unwrap_or("")),
        ]
    }
}

#[derive(Deserialize)]
pub(crate) struct GdtRes<T> {
    pub(crate) code: Option<i64>,
    pub(crate) message: Option<String>,
    pub(crate) message_cn: Option<String>,
    pub(crate) data: T,
}

#[derive(Deserialize)]
pub(crate) struct GdtData<T> {
    #[serde(default)]
    pub(crate) list: Vec<T>,
    pub(crate) cursor_page_info: Option<GdtCursor>,
}
