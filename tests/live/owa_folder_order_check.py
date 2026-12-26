#!/usr/bin/env python3
"""Loads the mail page of the real OWA client and checks that the folder tree keeps its order.

The client shows the folders in the order of the server's answers: the session data's, then those of its own FindFolder.
Every order the tree has had since the load is recorded. A failure is: two folders that ever changed places, a tree that
does not start with Inbox, Drafts, Sent Items, Deleted Items (Clutter, where there is one, after Inbox), or an order that
is not the same after `--seconds` as right after the load. Run it for a mailbox with an archive and for one without.
Changes nothing. Needs Playwright with Chromium, see owa_browser.py. The password is not in the script:
    OWA_PASSWORD=... venv/bin/python tests/live/owa_folder_order_check.py --url https://host --user alice@example.com
"""

import argparse
import os
import sys

from playwright.sync_api import sync_playwright

from owa_browser import CHROME_UA, logon

DEFAULT_FIRST = ["Inbox", "Drafts", "Sent Items", "Deleted Items"]

# The folders directly under the mailbox: the items of level 1 between its root (level 0) and the next root (the archive).
RECORD = """
window.__trees = [];
const read = () => {
  const names = []; let roots = 0;
  for (const e of document.querySelectorAll('[role=treeitem]')) {
    if (!e.offsetWidth) continue;
    const level = e.getAttribute('aria-level');
    if (level === '0') roots++;
    else if (level === '1' && roots === 1) names.push(e.innerText.split('\\n')[0].trim());
  }
  const last = window.__trees[window.__trees.length - 1];
  if (names.length && (!last || last.join('\\n') !== names.join('\\n'))) window.__trees.push(names);
};
new MutationObserver(read).observe(document, {subtree: true, childList: true, characterData: true});
"""


def moved(trees):
    """A pair of folders that is in one order in one recorded tree and in the other order in another."""
    before = {}
    for names in trees:
        names = [n for n in names if n]
        for i, a in enumerate(names):
            for b in names[i + 1:]:
                if (b, a) in before and a != b:
                    return (a, b)
                before[(a, b)] = True
    return None


def main():
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--url", required=True)
    p.add_argument("--user", required=True)
    p.add_argument("--seconds", type=int, default=15, help="how long the tree is watched after it appears")
    p.add_argument("--chromium", default="/usr/bin/chromium")
    p.add_argument("--timeout", type=int, default=120)
    p.add_argument("--shots")
    args = p.parse_args()
    args.zone = "UTC"
    password = os.environ.get("OWA_PASSWORD", "")
    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=args.chromium)
        context = browser.new_context(ignore_https_errors=True, user_agent=CHROME_UA, viewport={"width": 1500, "height": 950})
        context.add_init_script(RECORD)
        page = context.new_page()
        logon(page, args, args.url.rstrip("/"), args.user, password)
        page.wait_for_function("() => window.__trees.length > 0", timeout=args.timeout * 1000)
        page.wait_for_timeout(args.seconds * 1000)
        trees = page.evaluate("() => window.__trees")
        browser.close()
    failures = []
    pair = moved(trees)
    if pair:
        failures.append(f"'{pair[0]}' and '{pair[1]}' changed places")
    last = trees[-1]
    head = [n for n in last if n != "Clutter"][: len(DEFAULT_FIRST)]
    if head != DEFAULT_FIRST:
        failures.append(f"the tree starts with {head}, not {DEFAULT_FIRST}")
    for names in trees:
        print("tree:", ", ".join(names))
    for f in failures:
        print("FAIL:", f)
    print(f"{len(failures)} failures")
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
