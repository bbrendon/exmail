//! EWS client: FindItem on Inbox at a fixed interval.

use crate::Ctx;
use crate::http::Http;
use crate::stats::{LErr, Res};
use std::time::Duration;

const REQ: &str = r#"<?xml version="1.0" encoding="utf-8"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types"><s:Header><t:RequestServerVersion Version="Exchange2013_SP1"/></s:Header><s:Body><m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:IndexedPageItemView MaxEntriesReturned="25" Offset="0" BasePoint="Beginning"/><m:SortOrder><t:FieldOrder Order="Descending"><t:FieldURI FieldURI="item:DateTimeReceived"/></t:FieldOrder></m:SortOrder><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem></s:Body></s:Envelope>"#;

pub async fn ews_user(ctx: &Ctx, u: usize, interval: Duration, offset: Duration) {
    let mut http = Http::new(ctx.addr(ctx.p_https), &ctx.login(u), &ctx.password(u));
    tokio::time::sleep(offset).await;
    loop {
        if ctx.stopped() {
            return;
        }
        let t0 = tokio::time::Instant::now();
        let r: Res<()> = ctx
            .op("ews.finditem", async {
                let (st, body) = http.request("POST", "/EWS/Exchange.asmx", &[("Content-Type", "text/xml; charset=utf-8")], REQ.as_bytes()).await?;
                if st == 401 {
                    return Err(LErr::new("auth", "HTTP 401"));
                }
                let text = String::from_utf8_lossy(&body);
                if st != 200 || !text.contains("NoError") {
                    return Err(LErr::proto(format!("HTTP {st}: {}", text.chars().take(120).collect::<String>())));
                }
                Ok(())
            })
            .await;
        let _ = r;
        tokio::time::sleep_until(t0 + interval).await;
    }
}
