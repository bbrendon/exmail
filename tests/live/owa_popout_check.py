#!/usr/bin/env python3
"""Does what a user does in the windows the real OWA client opens (projection.aspx) and reports every failure.

Two mailboxes are signed in (headless Chromium, Pacific time): a meeting is forwarded from the event form, an event, a
message, a reply and a new message are opened in windows of their own, a calendar and a message are printed (the preview
is in the page). Each step waits for its window and works in it.
A failure is: a step that does not finish, any HTTP answer of 400 or more, any console error or script error in any
window, and a `service.svc` answer with an error. The forward of a meeting is followed to the recipient: a meeting
request with the organizer, the time and the subject. Exits with 1 on a failure and hard-deletes what it made (subjects
start with `ZZcheck`). Needs Playwright with Chromium, see owa_browser.py. Credentials are never in the script:
    OWA_PASSWORD=... [OWA_PASSWORD2=...] venv/bin/python tests/live/owa_popout_check.py --url https://host \\
        --user alice@example.com --user2 bob@example.com --attendee carol@example.com [--shots DIR]
"""

import argparse
import os
import re
import signal
import sys
import uuid
from datetime import datetime
from zoneinfo import ZoneInfo

from playwright.sync_api import sync_playwright

from owa_actions_check import BROWSER_ZONE, CALL, PREFIX, ZONE, Actions, cleanup
from owa_browser import CHROME_UA, logon, shot, wait_inbox

# String files the client asks for and Exchange does not ship (the lab answers 404 as well; the client's script then fails
# on the empty answer). They are answered here, so that any other failed script is seen.
MISSING_ON_EXCHANGE = "**/resources/locale/*/owa-*-strings.json"
# What fails on the lab's Exchange too, or does not come from the server.
KNOWN = [
    r"appsforoffice\.microsoft\.com",  # Scripts of add-ins, from Microsoft's content network.
    r"^Failed to load resource",  # The console's copy of an answer that is judged by its address.
]


class Browser:
    """One signed-in browser with every window it opens."""

    def __init__(self, label, browser, failures):
        self.label, self.failures, self.watch = label, failures, Actions(label, failures)
        self.context = browser.new_context(ignore_https_errors=True, user_agent=CHROME_UA,
                                           viewport={"width": 1500, "height": 950}, timezone_id=BROWSER_ZONE)
        self.context.route(MISSING_ON_EXCHANGE, lambda route: route.fulfill(status=200, content_type="application/json", body="{}"))
        self.context.on("response", self.response)
        self.context.on("console", lambda m: m.type == "error" and self.report("console", m.text))
        self.context.on("weberror", lambda e: self.report("script", str(e.error)))
        self.page = self.context.new_page()

    def report(self, kind, text):
        if not any(re.search(k, text) for k in KNOWN):
            self.failures.append(f"[{self.label}, {self.watch.step}] {kind}: {text[:300]}")

    def response(self, r):
        if r.status >= 400:
            self.report("http", f"{r.status} {r.request.method} {r.url.partition('&')[0]}")
        self.watch.response(r)


def inbox_item(page, subject):
    """The inbox item with that subject, with the properties of a meeting request."""
    def call(action, body):
        return page.evaluate(CALL, [action, dict({"__type": f"{action}Request:#Exchange"}, **body)])["ResponseMessages"]["Items"][0]

    shape = {"__type": "ItemResponseShape:#Exchange", "BaseShape": "Default"}
    found = call("FindItem", {"Traversal": "Shallow", "ItemShape": shape,
                              "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}]})
    for i in found.get("RootFolder", {}).get("Items", []):
        if i.get("Subject") == subject:
            item = call("GetItem", {"ItemShape": dict(shape, BaseShape="AllProperties"),
                                    "ItemIds": [{"__type": "ItemId:#Exchange", "Id": i["ItemId"]["Id"]}]})
            return item["Items"][0]
    return None


def main():
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--url", required=True)
    p.add_argument("--user", required=True, help="organizes the meeting and forwards it")
    p.add_argument("--user2", required=True, help="gets the forwarded meeting")
    p.add_argument("--attendee", required=True, help="invited to the meeting; does not sign in")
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
    meeting = f"{PREFIX} meeting {uuid.uuid4().hex[:6]}"
    message = f"{PREFIX} mail {uuid.uuid4().hex[:6]}"
    failures = []
    with sync_playwright() as pw:
        chromium = pw.chromium.launch(headless=not args.headed, executable_path=args.chromium)
        both = [Browser("first", chromium, failures), Browser("second", chromium, failures)]
        p1, p2 = both[0].page, both[1].page
        for b, user, secret in ((both[0], args.user, password), (both[1], args.user2, password2)):
            b.page.set_default_timeout(ms)
            try:
                logon(b.page, args, base, user, secret)
                wait_inbox(b.page, args, b.label)
            except Exception as e:
                print(f"FAIL: [sign-in] {b.label} mailbox: {str(e).splitlines()[0]}")
                shot(b.page, args, f"failed-sign-in-{b.label}")
                sys.exit(1)

        def step(name, run):
            for b in both:
                b.watch.step = name
            try:
                run()
                for b in both:
                    b.page.wait_for_timeout(3000)
                print(f"done: {name}", flush=True)
            except Exception as e:
                failures.append(f"[{name}] step not finished: {str(e).splitlines()[0]}")
                print(f"STOP: {name}", flush=True)
                for b in both:
                    for n, window in enumerate(b.context.pages):
                        shot(window, args, f"failed-{name}-{b.label}-{n}".replace(" ", "-"))

        def calendar_view(page):
            page.goto(f"{base}/owa/?path=/calendar", wait_until="domcontentloaded")
            page.wait_for_selector("button:has-text('New')", timeout=ms)

        def pop_out(click, page_of_window=r"/owa/projection\.aspx"):
            """The window that `click` opens, once it is the pop-out page."""
            with p1.expect_popup(timeout=ms) as opened:
                click()
            window = opened.value
            window.set_default_timeout(ms)
            window.wait_for_url(re.compile(page_of_window), timeout=ms)
            window.wait_for_load_state("networkidle", timeout=ms)
            return window

        def button(window, title):
            """The visible button whose title is `title`, or ends with it."""
            return window.locator(f"button[title$='{title}'] >> visible=true").first

        def send_and_close(window):
            with window.expect_event("close", timeout=ms):
                window.locator("button[aria-label='Send'] >> visible=true").first.click()

        def address(window, to):
            field = window.locator("input[aria-label='To'], div[aria-label='To'] input").locator("visible=true").first
            field.click()
            window.keyboard.type(to)
            window.wait_for_timeout(3000)
            window.keyboard.press("Enter")
            window.wait_for_timeout(3000)

        def arrives(box, subject, step_name):
            for _ in range(args.timeout // 3):
                if inbox_item(box, subject):
                    return
                box.wait_for_timeout(3000)
            failures.append(f"[{step_name}] nothing with the subject {subject!r} arrived")

        def send_message():
            item = {"__type": "Message:#Exchange", "Subject": message, "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "HTML", "Value": "ZZ body text"},
                    "ToRecipients": [{"__type": "EmailAddress:#Exchange", "EmailAddress": args.user, "RoutingType": "SMTP"}]}
            p2.evaluate(CALL, ["CreateItem", {"__type": "CreateItemRequest:#Exchange", "MessageDisposition": "SendOnly", "Items": [item]}])
            arrives(p1, message, "a message")

        def select_message():
            p1.goto(f"{base}/owa/?path=/mail", wait_until="domcontentloaded")
            p1.wait_for_selector(f"text={message}", timeout=ms)
            p1.wait_for_timeout(3000)
            p1.locator(f"text={message}").first.click()
            p1.wait_for_timeout(3000)

        def open_in_window():
            select_message()
            window = pop_out(lambda: p1.locator(f"text={message}").first.dblclick())
            window.get_by_text("ZZ body text").locator("visible=true").first.wait_for(timeout=ms)
            shot(window, args, "message-window")
            window.close()

        def reply_in_window():
            select_message()
            p1.get_by_text("Reply all", exact=True).locator("visible=true").first.click()
            # The client refuses to open the draft in a window while it is still reading it.
            p1.wait_for_load_state("networkidle", timeout=ms)
            p1.wait_for_timeout(8000)
            # In the conversation view the reply opens inline and is expanded first; in the message view it is already whole.
            if button(p1, "Expand").count():
                button(p1, "Expand").click()
                p1.wait_for_timeout(3000)
            window = pop_out(lambda: button(p1, "in a separate window").click())
            window.wait_for_selector("button[aria-label='Send'] >> visible=true", timeout=ms)
            shot(window, args, "reply-window")
            send_and_close(window)
            arrives(p2, f"Re: {message}", "reply in a window")

        def new_in_window():
            p1.goto(f"{base}/owa/?path=/mail", wait_until="domcontentloaded")
            p1.wait_for_selector("button[title='More new commands']", timeout=ms)
            p1.wait_for_timeout(3000)
            p1.click("button[title='More new commands']")
            p1.click("[role=menuitem]:has-text('Email message')")
            window = pop_out(lambda: button(p1, "in a separate window").click())
            address(window, args.user2)
            window.locator("input[aria-label*='subject' i]").locator("visible=true").first.fill(f"{message} new")
            window.wait_for_timeout(2000)
            shot(window, args, "new-window")
            send_and_close(window)
            arrives(p2, f"{message} new", "new message in a window")

        def event_in_window():
            calendar_view(p1)
            p1.locator(f"text={meeting}").first.dblclick()
            p1.wait_for_selector("input[aria-label='Add a title for the event']", timeout=ms)
            p1.wait_for_timeout(3000)
            # This window is the start page again, the query moved to the fragment.
            window = pop_out(lambda: button(p1, "in a separate window").click(), r"ispopout=1")
            title = window.locator("input[aria-label='Add a title for the event']").locator("visible=true").first
            title.wait_for(timeout=ms)
            window.wait_for_timeout(3000)
            if title.input_value() != meeting:
                failures.append(f"[event in a window] the title is {title.input_value()!r}")
            shot(window, args, "event-window")
            window.close()

        def print_preview(page, name):
            cancel = page.get_by_role("button", name="Cancel").locator("visible=true").last
            cancel.wait_for(timeout=ms)
            page.wait_for_timeout(3000)
            shot(page, args, name)
            cancel.click()

        def print_message():
            select_message()
            p1.locator("button[title='More actions'] >> visible=true").first.click()
            p1.get_by_text("Print", exact=True).locator("visible=true").last.click()
            print_preview(p1, "print-message")

        def print_calendar():
            calendar_view(p1)
            p1.wait_for_timeout(3000)
            p1.locator("button:has-text('Print') >> visible=true").first.click()
            print_preview(p1, "print-calendar")

        def new_meeting():
            calendar_view(p1)
            p1.locator("button:has-text('New')").first.click()
            p1.fill("input[aria-label='Add a title for the event']", meeting)
            p1.fill("input[aria-label='start time']", "10:00 AM")
            p1.keyboard.press("Tab")
            p1.click("input[aria-label='Add people']")
            p1.keyboard.type(args.attendee)
            p1.wait_for_timeout(3000)
            p1.keyboard.press("Enter")
            p1.wait_for_timeout(3000)
            p1.locator("button[aria-label='Send'] >> visible=true").first.click()
            p1.wait_for_timeout(3000)
            past = p1.get_by_text("Event occurs in the past", exact=True)
            if past.count():  # Asked when 10:00 today is over.
                p1.get_by_role("button", name="Send", exact=True).locator("visible=true").last.click()

        def forward_meeting():
            calendar_view(p1)
            p1.locator(f"text={meeting}").first.dblclick()
            p1.wait_for_selector("input[aria-label='Add a title for the event']", timeout=ms)
            p1.wait_for_timeout(3000)
            # The arrow beside "Reply all" opens Reply, Reply all, Forward.
            box = p1.get_by_text("Reply all", exact=True).locator("visible=true").last.bounding_box()
            p1.mouse.click(box["x"] + box["width"] + 14, box["y"] + box["height"] / 2)
            window = pop_out(lambda: p1.get_by_text("Forward", exact=True).locator("visible=true").last.click())
            address(window, args.user2)
            shot(window, args, "forward-window")
            send_and_close(window)

        def forwarded_meeting():
            item, subject = None, f"Fw: {meeting}"
            for _ in range(args.timeout // 3):
                item = inbox_item(p2, subject)
                if item:
                    break
                p2.wait_for_timeout(3000)
            if not item:
                failures.append(f"[forwarded meeting] nothing with the subject {subject!r} arrived")
                return
            organizer = (item.get("Organizer") or {}).get("Mailbox", {}).get("EmailAddress", "")
            start = datetime.fromisoformat(item["Start"].replace("Z", "+00:00")).astimezone(ZoneInfo(BROWSER_ZONE))
            if item.get("ItemClass") != "IPM.Schedule.Meeting.Request":
                failures.append(f"[forwarded meeting] arrived as {item.get('ItemClass')}")
            if organizer.lower() != args.user.lower():
                failures.append(f"[forwarded meeting] organizer {organizer!r}")
            if (start.hour, start.minute) != (10, 0):
                failures.append(f"[forwarded meeting] made for 10:00 Pacific, arrived as {start:%H:%M}")

        try:
            step("new meeting", new_meeting)
            step("forward the meeting", forward_meeting)
            step("the forwarded meeting", forwarded_meeting)
            step("event in a window", event_in_window)
            step("print the calendar", print_calendar)
            step("a message", send_message)
            step("message in a window", open_in_window)
            step("print a message", print_message)
            step("reply in a window", reply_in_window)
            step("new message in a window", new_in_window)
        finally:
            for b in both:
                b.watch.step = "cleanup"
                try:
                    b.page.goto(f"{base}/owa/?path=/mail", wait_until="domcontentloaded")
                    b.page.wait_for_selector("text=Inbox", timeout=ms)
                    left = cleanup(b.page)
                    if left:
                        failures.append(f"[cleanup] {left} {PREFIX} items left in the {b.label} mailbox")
                except Exception as e:
                    failures.append(f"[cleanup] {b.label}: {str(e).splitlines()[0]}")
            chromium.close()
    print(f"{len(failures)} failures")
    for f in failures:
        print(f"FAIL: {f}")
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
