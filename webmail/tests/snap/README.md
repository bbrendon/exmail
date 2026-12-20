# /mail/ UI snapshots against live 365

`snap.js` records the structure of a part of the page: every button, menu item, tab, field and heading with its
accessible name, size, font, icon, label and chevron position (mail content is masked). The same script was run on
live Microsoft 365 Outlook on the web (reference captures, git-ignored, in
`analysis/raw/webmail-ref/live-2026-12-19/365/<scenario>.json`, viewport 1457x812, light theme, Classic ribbon).

Each `*.snap.ts` here drives /mail/ (a local exmail, as the e2e tests start it) into the same scenarios and writes
`<scenario>.json` with the same names to `SNAP_OUT` (default `analysis/raw/webmail-ref/live-2026-12-19/mail-local/`).
Then

    python3 analysis/raw/webmail-ref/live-2026-12-19/tools/diff.py --mail mail-local [scenario ...]

lists, per scenario, what /mail/ is missing, what it has extra, order differences and size/position differences over
2px. Colours are not compared (the reference is light theme).

Run: `npm run build && cargo build -p exmail && EXMAIL_BIN=../target/debug/exmail npx playwright test -c snap.config.ts`.
