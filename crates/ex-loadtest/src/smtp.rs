//! SMTP: authenticated submission (587, STARTTLS, AUTH PLAIN) and unauthenticated inbound (25).

use crate::Ctx;
use crate::msg::Msg;
use crate::net::Conn;
use crate::stats::{LErr, Res};
use base64::Engine;

async fn reply(c: &mut Conn) -> Res<(u16, String)> {
    let mut text = String::new();
    loop {
        let l = c.line().await?;
        let code: u16 = l.get(..3).and_then(|s| s.parse().ok()).ok_or_else(|| LErr::proto(format!("bad SMTP reply {l:?}")))?;
        text.push_str(&l);
        if l.as_bytes().get(3) != Some(&b'-') {
            return Ok((code, text));
        }
    }
}

async fn expect(c: &mut Conn, want: u16, what: &str) -> Res<()> {
    let (code, text) = reply(c).await?;
    if code == want {
        Ok(())
    } else if code == 535 || code == 530 {
        Err(LErr::new("auth", format!("{what}: {text}")))
    } else if (400..500).contains(&code) {
        Err(LErr::new("smtp4xx", format!("{what}: {text}")))
    } else {
        Err(LErr::proto(format!("{what}: expected {want}, got {text}")))
    }
}

async fn cmd(c: &mut Conn, line: &str, want: u16) -> Res<()> {
    c.send(format!("{line}\r\n").as_bytes()).await?;
    c.flush().await?;
    expect(c, want, line.split(' ').next().unwrap_or(line)).await
}

async fn transaction(c: &mut Conn, from: &str, m: &Msg) -> Res<()> {
    cmd(c, &format!("MAIL FROM:<{from}>"), 250).await?;
    cmd(c, &format!("RCPT TO:<{}>", m.to), 250).await?;
    cmd(c, "DATA", 354).await?;
    c.send(&m.header()).await?;
    c.send(&m.payload).await?;
    c.send(b".\r\n").await?;
    c.flush().await?;
    expect(c, 250, "end of DATA").await
}

pub async fn submit(ctx: &Ctx, user: usize, m: Msg) -> Res<()> {
    let addr = ctx.addr(ctx.p_submission);
    let (login, pw) = (ctx.login(user), ctx.password(user));
    let mut c = ctx
        .op("smtp.connect_auth", async {
            let mut c = Conn::tcp(addr).await?;
            expect(&mut c, 220, "banner").await?;
            cmd(&mut c, "EHLO load.client", 250).await?;
            cmd(&mut c, "STARTTLS", 220).await?;
            let mut c = c.starttls().await?;
            cmd(&mut c, "EHLO load.client", 250).await?;
            // Exchange's submission connector offers LOGIN only (AuthSmtpCommandParser).
            let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
            cmd(&mut c, "AUTH LOGIN", 334).await?;
            cmd(&mut c, &b64(&login), 334).await?;
            cmd(&mut c, &b64(&pw), 235).await?;
            Ok(c)
        })
        .await?;
    let r = ctx.op("smtp.data", transaction(&mut c, &login, &m)).await;
    let _ = c.send(b"QUIT\r\n").await;
    r
}

/// Mail arriving from the outside world on port 25.
pub async fn inbound(ctx: &Ctx, m: Msg, op: &'static str) -> Res<()> {
    let addr = ctx.addr(ctx.p_smtp);
    ctx.op(op, async {
        let mut c = Conn::tcp(addr).await?;
        expect(&mut c, 220, "banner").await?;
        cmd(&mut c, "EHLO mx.elsewhere.net", 250).await?;
        let r = transaction(&mut c, "sender@elsewhere.net", &m).await;
        let _ = c.send(b"QUIT\r\n").await;
        r
    })
    .await
}
