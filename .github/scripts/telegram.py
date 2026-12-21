#!/usr/bin/env python3
"""Telegram release announcement for the Build workflow (stdlib only)."""
import argparse
import http.client
import json
import sys
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone

RETRIES = 4
RETRY_WAIT = 10  # seconds


class TelegramError(Exception):
    pass


def reply_markup(args):
    url = f"https://github.com/{args.repo}/blob/main/changelog.md"
    return {"inline_keyboard": [[{"text": "Changelog", "url": url}]]}


def duration(started_at):
    start = datetime.fromisoformat(started_at.replace("Z", "+00:00"))
    if start.tzinfo is None:
        start = start.replace(tzinfo=timezone.utc)
    secs = max(0, int((datetime.now(timezone.utc) - start).total_seconds()))
    h, rem = divmod(secs, 3600)
    m, s = divmod(rem, 60)
    return (f"{h}h " if h else "") + (f"{m}m " if h or m else "") + f"{s}s"


def build_time(started_at):
    """The build time line, "" when the start time is missing or unreadable."""
    if not started_at:
        return ""
    try:
        return f"🔨 Build time: **{duration(started_at)}**\n\n"
    except ValueError:
        return ""


def md_escape(text):
    return "".join("\\" + c if c in "[]()|*_`\\" else c for c in text)


def done_markdown(args):
    return (
        f"✅ **[hdsync {md_escape(args.version)}]"
        f"(https://github.com/{args.repo}/releases/tag/{args.version})** is out!\n\n"
        + build_time(args.started_at)
        + "**Update:** open hdsync → click update"
    )


def post_once(token, method, body, content_type):
    req = urllib.request.Request(
        f"https://api.telegram.org/bot{token}/{method}",
        data=body,
        headers={"Content-Type": content_type},
    )
    try:
        urllib.request.urlopen(req, timeout=60).read()
    except urllib.error.HTTPError as e:
        try:
            desc = json.loads(e.read()).get("description", "")
        except Exception:
            desc = ""
        raise TelegramError(f"Telegram error (HTTP {e.code}): {desc}") from None
    except (OSError, http.client.HTTPException) as e:
        why = getattr(e, "reason", None) or str(e) or type(e).__name__
        raise TelegramError(f"Telegram request failed: {why}") from None


def post(token, method, body, content_type):
    """post_once, retried RETRIES times, RETRY_WAIT seconds apart."""
    for attempt in range(RETRIES + 1):
        try:
            return post_once(token, method, body, content_type)
        except TelegramError as e:
            if attempt == RETRIES:
                raise
            print(
                f"Warning: {method} failed, retrying in {RETRY_WAIT} s ({attempt + 1}/{RETRIES}): {e}",
                file=sys.stderr,
            )
            time.sleep(RETRY_WAIT)


def send_rich(args, markdown):
    body = json.dumps(
        {
            "chat_id": args.chat,
            "rich_message": {"markdown": markdown},
            "reply_markup": reply_markup(args),
        }
    ).encode()
    post(args.token, "sendRichMessage", body, "application/json")


def main():
    try:
        run()
    except TelegramError as e:
        sys.exit(str(e))


def run():
    p = argparse.ArgumentParser()
    p.add_argument("--token", default="")
    p.add_argument("--chat", default="")
    p.add_argument("--version", required=True, help="the release tag")
    p.add_argument("--repo", required=True)
    p.add_argument("--started-at", default="")
    p.add_argument("--dry-run", action="store_true")
    args = p.parse_args()

    markdown = done_markdown(args)
    if args.dry_run:
        print(markdown)
        print(f"[button: Changelog -> {reply_markup(args)['inline_keyboard'][0][0]['url']}]")
        return
    send_rich(args, markdown)


if __name__ == "__main__":
    main()
