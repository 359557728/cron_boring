mod client;
mod types;

use crate::{D1_BINDING, en_var};
use client::{GdtClient, fields_json};
use types::{GdtAdv, GdtAgency, GdtData};
use worker::{D1PreparedStatement, Env, MessageBatch, MessageExt, Result, console_log};

pub use types::AdvertiserJob;

const QUEUE_BINDING: &str = "GDT_ADVERTISER_QUEUE";
const PAGE_SIZE: usize = 100;
const ADV_FIELDS: &[&str] = &[
    "account_id",
    "daily_budget",
    "agency_account_id",
    "system_status",
];
const SQL_ADV_UPSERT: &str = "INSERT INTO gdt_advertiser (account_id, daily_budget, agency_account_id, system_status) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(account_id) DO UPDATE SET daily_budget = excluded.daily_budget, agency_account_id = excluded.agency_account_id, system_status = excluded.system_status, sync_time = CURRENT_TIMESTAMP";

pub(crate) async fn consume(batch: MessageBatch<AdvertiserJob>, env: Env) -> Result<()> {
    let gdt = GdtClient::new(en_var(&env, "GDT_ACCESS_TOKEN").await?)?;
    let db = env.d1(D1_BINDING)?;
    let stmt = db.prepare(SQL_ADV_UPSERT);
    let queue = env.queue(QUEUE_BINDING)?;
    let fields = fields_json(ADV_FIELDS);
    for message in batch.messages()? {
        let job = message.body();
        let mut query = vec![
            ("fields", fields.clone()),
            ("pagination_mode", "PAGINATION_MODE_CURSOR".to_owned()),
            ("page_size", PAGE_SIZE.to_string()),
            ("agency_id", job.agency_id.to_string()),
        ];
        if let Some(cursor) = job.cursor {
            query.push(("cursor", cursor.to_string()));
        }
        let page: GdtData<GdtAdv> = gdt.get("/advertiser/get", &query).await?;
        let stmts: Vec<D1PreparedStatement> = page
            .list
            .iter()
            .filter(|r| r.account_id.is_some())
            .map(|r| stmt.bind_refs(r.d1().iter()))
            .collect::<Result<Vec<_>>>()?;
        let count = stmts.len();
        if !stmts.is_empty() {
            db.batch(stmts).await?;
        }
        console_log!(
            "synced page agency={} cursor={:?} count={count}",
            job.agency_id,
            job.cursor
        );
        if let Some(cursor) = page
            .cursor_page_info
            .filter(|c| c.has_more)
            .and_then(|c| c.cursor)
        {
            queue
                .send(AdvertiserJob {
                    agency_id: job.agency_id,
                    cursor: Some(cursor),
                })
                .await?;
        }
        message.ack();
    }
    Ok(())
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
                ("page_size", PAGE_SIZE.to_string()),
            ],
        )
        .await?;
    console_log!(
        "gdt agencies fetched: count={}, agencies={:?}",
        agencies.list.len(),
        agencies.list
    );
    let jobs: Vec<AdvertiserJob> = agencies
        .list
        .into_iter()
        .filter_map(|a| a.account_id)
        .map(|agency_id| AdvertiserJob {
            agency_id,
            cursor: None,
        })
        .collect();
    let count = jobs.len();
    let queue = env.queue(QUEUE_BINDING)?;
    for chunk in jobs.chunks(100) {
        queue.send_batch(chunk.to_vec()).await?;
    }
    console_log!("enqueued {count} advertiser jobs");
    Ok(())
}
