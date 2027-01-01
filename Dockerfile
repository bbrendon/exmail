# exmail container image. Alternative to the LXC install (docs/install.md): same binaries, same data layout.
#   docker build -t exmail .
#   docker run -d --name exmail --network host \
#     -v /srv/exmail/data:/var/lib/exmail -v /srv/exmail/etc:/etc/exmail:ro exmail
# /etc/exmail/exmail.toml must exist (copy config/exmail.example.toml). See docs/install.md "Docker".

FROM rust:trixie AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# The web mail bundle (webmail/dist when built, else the placeholder) is embedded by crates/ex-webmail/build.rs.
COPY webmail ./webmail
RUN cargo build --release --locked -p exmail -p ex-migrate -p ex-directory

FROM debian:trixie-slim
# libcap2-bin: the non-root user binds 25/443/587/... through a file capability on the binary.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates libcap2-bin \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --user-group --home-dir /var/lib/exmail --no-create-home --shell /usr/sbin/nologin exmail \
 && install -d -m 0750 -o exmail -g exmail /var/lib/exmail \
 && install -d -m 0750 -o root -g exmail /etc/exmail
COPY --from=builder /src/target/release/exmail /src/target/release/exmail-migrate /usr/local/bin/
RUN setcap cap_net_bind_service=+ep /usr/local/bin/exmail
COPY config/exmail.example.toml /usr/share/exmail/exmail.example.toml

USER exmail
VOLUME /var/lib/exmail
# The configuration is mounted at /etc/exmail/exmail.toml (read-only is fine; certificates beside it).
ENV RUST_LOG=info

# HTTPS, SMTP, submission (STARTTLS), submissions (TLS), IMAP, IMAPS, POP3, POP3S. Add the plain-HTTP listener port
# you configure under [listen] http (e.g. 8080) when HAProxy runs on another host, and 80 for the automatic certificate (docs/acme.md).
EXPOSE 443 25 587 465 143 993 110 995

# Real client addresses: bridge networking hides them behind Docker's NAT. Use `--network host`, or put HAProxy in
# front and enable the PROXY protocol ([proxy] in the configuration; docs/haproxy.md).
#
# Health check: GET /healthcheck on the plain-HTTP listener. curl is not in the slim image, bash is. It needs
# `[listen] http = "0.0.0.0:8080"` (or any address; set EXMAIL_HEALTH_ADDR=host:port to match, loopback is always
# allowed). Without a plain-HTTP listener the container is reported "unhealthy": disable with --no-healthcheck.
ENV EXMAIL_HEALTH_ADDR=127.0.0.1:8080
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
  CMD ["bash", "-c", "exec 3<>/dev/tcp/${EXMAIL_HEALTH_ADDR%:*}/${EXMAIL_HEALTH_ADDR##*:} && printf 'GET /healthcheck HTTP/1.0\\r\\nHost: x\\r\\n\\r\\n' >&3 && head -n1 <&3 | grep -q ' 200'"]

# exmail has no SIGTERM handler: the process ends at once, which SQLite's WAL tolerates. SIGHUP reloads the certificate.
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/exmail", "--config", "/etc/exmail/exmail.toml"]
CMD ["serve"]
