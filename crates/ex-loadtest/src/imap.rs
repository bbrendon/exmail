//! IMAP clients: IDLE users and polling users.

use crate::Ctx;
use crate::msg::{now_ms, parse_lt};
use crate::net::Conn;
use crate::stats::{LErr, Res};
use std::time::Duration;

pub struct Imap {
    c: Conn,
    tag: u32,
}

impl Imap {
    pub async fn connect(ctx: &Ctx) -> Res<Imap> {
        let mut c = Conn::tls(ctx.addr(ctx.p_imaps)).await?;
        let g = c.line().await?;
        if !g.starts_with("* OK") {
            return Err(LErr::proto(format!("greeting {g:?}")));
        }
        Ok(Imap { c, tag: 0 })
    }

    /// Reads one response line, folding literals (`{n}`) into the line text.
    async fn resp_line(&mut self) -> Res<String> {
        let mut full = self.c.line().await?;
        loop {
            let Some(rest) = full.strip_suffix('}') else { return Ok(full) };
            let Some(open) = rest.rfind('{') else { return Ok(full) };
            let Ok(n) = rest[open + 1..].parse::<usize>() else { return Ok(full) };
            if n > 16 * 1024 * 1024 {
                return Err(LErr::proto("literal too large"));
            }
            let lit = self.c.read_n(n).await?;
            full.push('\u{1}');
            full.push_str(&String::from_utf8_lossy(&lit));
            full.push('\u{1}');
            full.push_str(&self.c.line().await?);
        }
    }

    pub async fn cmd(&mut self, line: &str) -> Res<Vec<String>> {
        self.tag += 1;
        let tag = format!("t{}", self.tag);
        self.c.send(format!("{tag} {line}\r\n").as_bytes()).await?;
        self.c.flush().await?;
        self.collect(&tag).await
    }

    async fn collect(&mut self, tag: &str) -> Res<Vec<String>> {
        let mut out = Vec::new();
        loop {
            let l = self.resp_line().await?;
            if let Some(r) = l.strip_prefix(tag).and_then(|r| r.strip_prefix(' ')) {
                return if r.starts_with("OK") {
                    Ok(out)
                } else if line_is_auth_fail(r) {
                    Err(LErr::new("auth", r.to_owned()))
                } else {
                    Err(LErr::proto(r.to_owned()))
                };
            }
            out.push(l);
        }
    }

    pub async fn login(&mut self, user: &str, pw: &str) -> Res<()> {
        self.cmd(&format!("LOGIN \"{user}\" \"{pw}\"")).await.map(|_| ())
    }

    /// SELECT INBOX; returns UIDNEXT.
    pub async fn select(&mut self) -> Res<u32> {
        let lines = self.cmd("SELECT INBOX").await?;
        for l in &lines {
            if let Some(i) = l.find("UIDNEXT ") {
                let n: String = l[i + 8..].chars().take_while(|c| c.is_ascii_digit()).collect();
                return n.parse().map_err(|_| LErr::proto(format!("UIDNEXT {l:?}")));
            }
        }
        Err(LErr::proto("SELECT without UIDNEXT"))
    }
}

fn line_is_auth_fail(r: &str) -> bool {
    r.contains("AUTHENTICATIONFAILED") || r.contains("Invalid credentials") || r.contains("LOGIN failed")
}

/// (uid, send time) of fetched messages with uid >= first.
fn parse_fetch(lines: &[String], first: u32) -> Vec<(u32, Option<i64>)> {
    let mut v = Vec::new();
    for l in lines {
        let Some(i) = l.find("FETCH") else { continue };
        let Some(j) = l[i..].find("UID ") else { continue };
        let digits: String = l[i + j + 4..].chars().take_while(|c| c.is_ascii_digit()).collect();
        let Ok(uid) = digits.parse::<u32>() else { continue };
        if uid >= first {
            v.push((uid, parse_lt(l)));
        }
    }
    v
}

fn uid_set(v: &[(u32, Option<i64>)]) -> String {
    v.iter().map(|(u, _)| u.to_string()).collect::<Vec<_>>().join(",")
}

/// Fetches messages newer than `last`, records delivery latency, marks them read. Returns the new `last`.
async fn fetch_new(ctx: &Ctx, im: &mut Imap, last: u32, path: &str) -> Res<u32> {
    let lines = ctx.op("imap.fetch_new", im.cmd(&format!("UID FETCH {}:* (UID FLAGS BODY.PEEK[HEADER.FIELDS (SUBJECT)])", last + 1))).await?;
    let now = now_ms();
    let new = parse_fetch(&lines, last + 1);
    for (_, t) in &new {
        if let Some(t) = t {
            ctx.stats.delivery(path, now - t);
        }
    }
    if new.is_empty() {
        return Ok(last);
    }
    ctx.op("imap.store_seen", im.cmd(&format!("UID STORE {} +FLAGS (\\Seen)", uid_set(&new)))).await?;
    Ok(new.iter().map(|(u, _)| *u).max().unwrap_or(last).max(last))
}

/// Long-lived connection in IDLE; wakes on EXISTS, fetches, goes back to IDLE.
pub async fn idle_user(ctx: &Ctx, u: usize) {
    let (login, pw) = (ctx.login(u), ctx.password(u));
    let mut last_known: Option<u32> = None;
    loop {
        if ctx.stopped() {
            return;
        }
        let r: Res<()> = async {
            let mut im = ctx.op("imap.connect", Imap::connect(ctx)).await?;
            ctx.op("imap.login", im.login(&login, &pw)).await?;
            let next = ctx.op("imap.select", im.select()).await?;
            let mut last = last_known.unwrap_or(next - 1);
            if last_known.is_some() {
                last = fetch_new(ctx, &mut im, last, "imap-idle").await?;
            }
            last_known = Some(last);
            loop {
                im.tag += 1;
                let tag = format!("t{}", im.tag);
                let t0 = std::time::Instant::now();
                im.c.send(format!("{tag} IDLE\r\n").as_bytes()).await?;
                im.c.flush().await?;
                let l = tokio::time::timeout(Duration::from_secs(ctx.op_timeout), im.resp_line())
                    .await
                    .map_err(|_| LErr::new("timeout", "IDLE continuation"))??;
                if !l.starts_with('+') {
                    return Err(LErr::proto(format!("IDLE: {l:?}")));
                }
                ctx.stats.ok("imap.idle_start", t0.elapsed());
                // Wait for an EXISTS, or leave IDLE periodically as clients do.
                let mut exists = false;
                let wait = tokio::time::timeout(Duration::from_secs(ctx.idle_refresh), async {
                    loop {
                        let l = im.resp_line().await?;
                        if l.starts_with('*') && l.ends_with("EXISTS") {
                            return Ok::<_, LErr>(());
                        }
                        if l.starts_with(&tag) {
                            return Err(LErr::proto(format!("IDLE ended by server: {l}")));
                        }
                    }
                })
                .await;
                match wait {
                    Ok(Ok(())) => exists = true,
                    Ok(Err(e)) => return Err(e),
                    Err(_) => {}
                }
                im.c.send(b"DONE\r\n").await?;
                im.c.flush().await?;
                tokio::time::timeout(Duration::from_secs(ctx.op_timeout), im.collect(&tag))
                    .await
                    .map_err(|_| LErr::new("timeout", "DONE"))??;
                if exists {
                    last = fetch_new(ctx, &mut im, last, "imap-idle").await?;
                    last_known = Some(last);
                }
            }
        }
        .await;
        if let Err(e) = r {
            ctx.sess_err("imap.session", &e);
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Opens a fresh session every `interval`, fetches what is new, reads flag state, marks read, logs out.
pub async fn poll_user(ctx: &Ctx, u: usize, interval: Duration, offset: Duration) {
    let (login, pw) = (ctx.login(u), ctx.password(u));
    tokio::time::sleep(offset).await;
    let mut last: Option<u32> = None;
    loop {
        if ctx.stopped() {
            return;
        }
        let t0 = tokio::time::Instant::now();
        let r: Res<()> = async {
            let mut im = ctx.op("imap.connect", Imap::connect(ctx)).await?;
            ctx.op("imap.login", im.login(&login, &pw)).await?;
            let next = ctx.op("imap.select", im.select()).await?;
            let l = match last {
                Some(l) => fetch_new(ctx, &mut im, l, "imap-poll").await?,
                None => next - 1,
            };
            let lo = l.saturating_sub(49).max(1);
            ctx.op("imap.fetch_flags", im.cmd(&format!("UID FETCH {lo}:* (UID FLAGS)"))).await?;
            last = Some(l);
            let _ = im.cmd("LOGOUT").await;
            Ok(())
        }
        .await;
        if let Err(e) = r {
            ctx.sess_err("imap.session", &e);
        }
        tokio::time::sleep_until(t0 + interval).await;
    }
}
