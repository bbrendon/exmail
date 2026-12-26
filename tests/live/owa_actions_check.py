#!/usr/bin/env python3
"""Does what a user does in the real OWA client and reports every action the server refused. Run it before a deploy.

Two mailboxes are signed in (headless Chromium). The first one writes a message and a meeting, the second one reads,
replies and accepts, the first one forwards and cancels the meeting. Every `service.svc` answer of both browsers is
read: an answer with an error, or an HTTP error, is a failed action. The browser and the mailboxes are in Pacific
time, so that a time taken as UTC shows: the meeting is made for 10:00 and must be stored as 10:00 Pacific. A new
mailbox gets the zone at its first sign-in; one that chose another zone before fails the check. The script ends by
itself (`--deadline`), exits with 1 when an action or a step failed, and hard-deletes what it made (subjects start
with `ZZcheck`).

Needs Playwright with Chromium (any virtualenv), see owa_browser.py. Credentials are never in the script:
    OWA_PASSWORD=... [OWA_PASSWORD2=...] venv/bin/python tests/live/owa_actions_check.py --url https://host \\
        --user alice@example.com --user2 bob@example.com [--shots DIR]
The server logs the same failures as "OWA action failed".
"""

import argparse
import json
import os
import signal
import sys
import uuid
from datetime import datetime
from zoneinfo import ZoneInfo

from playwright.sync_api import sync_playwright

from owa_browser import CHROME_UA, logon, open_message, shot, wait_inbox

# Answers the lab gives to the same requests: not failures. (action, response code)
AS_EXCHANGE = {
    # A new mailbox has no `OWA.ViewStateConfiguration` yet; the client updates it at every start until it exists.
    ("UpdateUserConfiguration", "ErrorItemNotFound"),
}

PREFIX = "ZZcheck"
# The mailbox's zone (the choice at the first sign-in) and the same zone for the browser.
ZONE, BROWSER_ZONE = "Pacific Standard Time", "America/Los_Angeles"


class Actions:
    """The failed `service.svc` answers of one browser."""

    def __init__(self, label, failures):
        self.label, self.failures, self.step, self.seen = label, failures, "sign-in", 0

    def response(self, r):
        if "service.svc" not in r.url or "/s/" in r.url:
            return
        action = r.url.partition("action=")[2].partition("&")[0]
        self.seen += 1
        if r.status >= 400:
            self.failures.append(f"[{self.label}, {self.step}] {action}: HTTP {r.status}")
            return
        try:
            body = r.json()
        except Exception:
            return  # An attachment, or an answer without content (notification channel).
        body = body.get("Body", body) if isinstance(body, dict) else None
        if not isinstance(body, dict):
            return
        inner = body.get("ResponseMessages")
        messages = [body] + ((inner.get("Items") or []) if isinstance(inner, dict) else [])
        for m in (m for m in messages if isinstance(m, dict)):
            code = m.get("ResponseCode")
            error = m.get("ErrorCode")
            failed = m.get("ResponseClass") == "Error" or (isinstance(error, int) and error >= 400)
            if failed and (action, code) not in AS_EXCHANGE:
                self.failures.append(f"[{self.label}, {self.step}] {action}: {code or m.get('ExceptionName')} {m.get('MessageText') or m.get('FaultMessage') or ''}".rstrip())


# A request of the client's own kind, sent from the signed-in page (cleanup).
CALL = """async ([action, body]) => {
  const canary = (document.cookie.match(/X-OWA-CANARY=([^;]+)/) || [])[1];
  const header = {__type: "JsonRequestHeaders:#Exchange", RequestServerVersion: "V2017_08_18"};
  const r = await fetch("service.svc?action=" + action + "&EP=1", {method: "POST", credentials: "same-origin",
    headers: {"X-OWA-CANARY": canary, "Action": action, "Content-Type": "application/json; charset=utf-8"},
    body: JSON.stringify({__type: action + "JsonRequest:#Exchange", Header: header, Body: body})});
  return (await r.json()).Body;
}"""


def stored_start(page, subject):
    """The start of the calendar item with that subject as the store has it (a request without a zone answers in UTC)."""
    body = page.evaluate(CALL, ["FindItem", {"__type": "FindItemRequest:#Exchange", "Traversal": "Shallow",
        "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "AllProperties"},
        "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "calendar"}]}])
    items = body["ResponseMessages"]["Items"][0].get("RootFolder", {}).get("Items", [])
    starts = [i["Start"] for i in items if i.get("Subject") == subject]
    return datetime.fromisoformat(starts[0].replace("Z", "+00:00")) if starts else None


def cleanup(page):
    """Hard-deletes the items whose subject has the prefix; returns how many are left."""
    left = 0
    for folder in ("calendar", "inbox", "sentitems", "drafts", "deleteditems"):
        def find():
            body = page.evaluate(CALL, ["FindItem", {"__type": "FindItemRequest:#Exchange", "Traversal": "Shallow",
                "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "Default"},
                "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": folder}]}])
            items = body["ResponseMessages"]["Items"][0].get("RootFolder", {}).get("Items", [])
            return [{"__type": "ItemId:#Exchange", "Id": i["ItemId"]["Id"]} for i in items if PREFIX in (i.get("Subject") or "")]
        ids = find()
        if ids:
            page.evaluate(CALL, ["DeleteItem", {"__type": "DeleteItemRequest:#Exchange", "DeleteType": "HardDelete", "ItemIds": ids,
                "SendMeetingCancellations": "SendToNone", "SuppressReadReceipts": True}])
            left += len(find())
    return left


def main():
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--url", required=True)
    p.add_argument("--user", required=True)
    p.add_argument("--user2", required=True)
    p.add_argument("--shots")
    p.add_argument("--headed", action="store_true")
    p.add_argument("--timeout", type=int, default=90, help="seconds for one step")
    p.add_argument("--deadline", type=int, default=900, help="seconds for the whole run")
    p.add_argument("--chromium", help="path of a Chromium to use instead of Playwright's")
    args = p.parse_args()
    args.zone = ZONE
    password = os.environ.get("OWA_PASSWORD") or sys.exit("set OWA_PASSWORD")
    password2 = os.environ.get("OWA_PASSWORD2") or password

    def timed_out(*_):
        print(f"FAIL: not finished after {args.deadline} s", flush=True)
        os._exit(2)

    signal.signal(signal.SIGALRM, timed_out)
    signal.alarm(args.deadline)

    base, ms = args.url.rstrip("/"), args.timeout * 1000
    tag = uuid.uuid4().hex[:6]
    mail, meeting = f"{PREFIX} mail {tag}", f"{PREFIX} meeting {tag}"
    failures, pages, watches = [], [], []
    with sync_playwright() as pw:
        browser = pw.chromium.launch(headless=not args.headed, executable_path=args.chromium)
        for label, user, secret in (("first", args.user, password), ("second", args.user2, password2)):
            context = browser.new_context(ignore_https_errors=True, user_agent=CHROME_UA, viewport={"width": 1500, "height": 950},
                                          timezone_id=BROWSER_ZONE)
            page = context.new_page()
            page.set_default_timeout(ms)
            watch = Actions(label, failures)
            page.on("response", watch.response)
            try:
                logon(page, args, base, user, secret)
                wait_inbox(page, args, label)
            except Exception as e:
                print(f"FAIL: [sign-in] {label} mailbox: {str(e).splitlines()[0]}")
                shot(page, args, f"failed-sign-in-{label}")
                browser.close()
                sys.exit(1)
            pages.append(page)
            watches.append(watch)
        p1, p2 = pages

        def step(name, run):
            for w in watches:
                w.step = name
            try:
                run()
                for page in pages:
                    page.wait_for_timeout(3000)
                print(f"done: {name}", flush=True)
            except Exception as e:
                failures.append(f"[{name}] step not finished: {str(e).splitlines()[0]}")
                print(f"STOP: {name}", flush=True)
                shot(p1, args, f"failed-{name}-first".replace(" ", "-"))
                shot(p2, args, f"failed-{name}-second".replace(" ", "-"))

        def mail_view(page):
            page.goto(f"{base}/owa/?path=/mail", wait_until="domcontentloaded")
            page.wait_for_selector("text=Inbox", timeout=ms)

        def calendar_view(page):
            page.goto(f"{base}/owa/?path=/calendar", wait_until="domcontentloaded")
            page.wait_for_selector("button:has-text('New')", timeout=ms)

        def send_mail():
            mail_view(p1)
            p1.click("button[title='More new commands']")
            p1.click("[role=menuitem]:has-text('Email message')")
            p1.wait_for_selector("div[aria-label='Message body']")
            # The recipient last: the client moves the focus back to the field while it resolves a name.
            p1.click("input[aria-label='Add a subject'], input[placeholder='Add a subject']")
            p1.keyboard.type(mail)
            p1.click("div[aria-label='Message body']")
            p1.keyboard.type("ZZcheck body")
            p1.click("div[aria-label='To'] input, input[aria-label='To']")
            p1.keyboard.type(args.user2)
            p1.wait_for_timeout(3000)
            p1.keyboard.press("Enter")
            p1.wait_for_timeout(4000)
            p1.locator("button[aria-label='Send'] >> visible=true").first.click()
            mail_view(p2)
            open_message(p2, args, mail, "ZZcheck body")

        def reply():
            p2.get_by_text("Reply all", exact=True).locator("visible=true").first.click()
            editor = p2.locator("div[aria-label='Message body']").locator("visible=true").last
            editor.click()
            p2.keyboard.type("ZZcheck answer")
            p2.locator("button[aria-label='Send'] >> visible=true").first.click()

        def flag_and_delete():
            mail_view(p1)
            p1.locator(f"text={mail}").first.click()
            p1.wait_for_timeout(3000)
            p1.keyboard.press("Insert")  # Flag.
            p1.wait_for_timeout(2000)
            p1.keyboard.press("Delete")

        def new_meeting():
            calendar_view(p1)
            p1.locator("button:has-text('New')").first.click()
            p1.fill("input[aria-label='Add a title for the event']", meeting)
            p1.fill("input[aria-label='start time']", "10:00 AM")
            p1.keyboard.press("Tab")
            p1.click("input[aria-label='Add people']")
            p1.keyboard.type(args.user2)
            p1.wait_for_timeout(3000)
            p1.keyboard.press("Enter")
            p1.wait_for_timeout(3000)
            p1.locator("button[aria-label='Send'] >> visible=true").first.click()

        def meeting_time():
            start = stored_start(p1, meeting)
            if start is None:
                failures.append("[meeting time] the meeting is not in the calendar")
                return
            local = start.astimezone(ZoneInfo(BROWSER_ZONE))
            if (local.hour, local.minute) != (10, 0):
                failures.append(f"[meeting time] made for 10:00 Pacific, stored as {local:%H:%M} Pacific ({start:%H:%M} UTC);"
                                " is the mailbox in Pacific time?")

        def accept():
            mail_view(p2)
            p2.locator(f"text={meeting}").first.click()
            p2.locator("text=Accept").first.click()
            p2.locator("text=Send the response now").first.click()

        def open_event():
            calendar_view(p1)
            p1.locator(f"text={meeting}").first.dblclick()
            p1.wait_for_selector("input[aria-label='Add a title for the event']", timeout=ms)

        def forward_meeting():
            open_event()
            # The arrow beside "Reply all" opens Reply, Reply all, Forward.
            box = p1.get_by_text("Reply all", exact=True).locator("visible=true").last.bounding_box()
            p1.mouse.click(box["x"] + box["width"] + 14, box["y"] + box["height"] / 2)
            with p1.expect_response(lambda r: "action=CreateItem" in r.url, timeout=ms):  # The draft of the forward.
                p1.get_by_text("Forward", exact=True).locator("visible=true").last.click()

        def cancel_meeting():
            open_event()
            p1.locator("button:has-text('Cancel')").first.click()
            p1.locator("button[aria-label='Send'] >> visible=true").last.click()

        try:
            step("send and read mail", send_mail)
            step("reply", reply)
            step("flag and delete mail", flag_and_delete)
            step("new meeting", new_meeting)
            step("the meeting's time", meeting_time)
            step("accept the meeting", accept)
            step("forward the meeting", forward_meeting)
            step("cancel the meeting", cancel_meeting)
        finally:
            for w in watches:
                w.step = "cleanup"
            for page, label in zip(pages, ("first", "second")):
                try:
                    mail_view(page)
                    left = cleanup(page)
                    if left:
                        failures.append(f"[cleanup] {left} {PREFIX} items left in the {label} mailbox")
                except Exception as e:
                    failures.append(f"[cleanup] {label}: {str(e).splitlines()[0]}")
            browser.close()
    print(f"{sum(w.seen for w in watches)} actions, {len(failures)} failures")
    for f in failures:
        print(f"FAIL: {f}")
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
