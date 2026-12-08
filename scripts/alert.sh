#!/usr/bin/env bash
# Tell the operator a job failed. Sourced by refresh-data.sh, backup-db.sh and
# deploy.sh, which run from cron or by hand, where nobody may be watching the
# exit code.
#
#   alert "text"     post to JUDGE_ALERT_WEBHOOK, or do nothing if it is unset
#
# The webhook is the one judgebot reports a tripped spend cap and its own
# scheduled refresh to: a Discord or Slack-style incoming webhook. It is read
# from the environment, else .env.deploy, else .env, by name only: neither
# file is sourced here, since .env holds values (JUDGE_ROLES) that are not
# shell syntax. In each place, when the plain variable is blank,
# JUDGE_ALERT_WEBHOOK_FILE (a path whose contents are the URL, as Compose's
# secrets give it, docs/DEPLOYMENT.md §4) is read through host_secret_path.
#
# The URL is a credential (whoever holds it can post to the channel), so it goes
# to curl or (GNU) wget on stdin and never into argv, where `ps` would show it.
# Nothing here can fail the caller: an alert that cannot be sent is logged.

# The value on the last `$2=` line of the file $1, quotes removed.
alert_line() {
  local line
  line="$(grep -E "^$2=" "$1" | tail -n 1)" || return 0
  line="${line#"$2"=}"
  line="${line%\"}"; line="${line#\"}"
  line="${line%\'}"; line="${line#\'}"
  printf '%s' "$line"
}

# Where a script on this host reads the file a NAME_FILE path names. A
# /run/secrets/<name> path exists only inside the containers, so when it is not
# here it is read from secrets/<name> in the checkout, the file Compose mounts
# there (docs/DEPLOYMENT.md §4, Secret files). The scripts run from the
# checkout's root. Any other path is read as it is.
host_secret_path() {
  local path="$1"
  case "$path" in
    /run/secrets/*) [ -e "$path" ] || path="secrets/${path#/run/secrets/}" ;;
  esac
  printf '%s' "$path"
}

# The contents of the file NAME_FILE value $1 names (blank: nothing), said
# when unreadable.
alert_file() {
  [ -n "$1" ] || return 0
  local path
  path="$(host_secret_path "$1")"
  if [ -r "$path" ]; then
    tr -d '\r' < "$path"
  else
    echo "alert: JUDGE_ALERT_WEBHOOK_FILE names $1, which cannot be read on this host (as $path)" >&2
  fi
}

alert_webhook() {
  if [ -n "${JUDGE_ALERT_WEBHOOK:-}" ]; then
    printf '%s' "$JUDGE_ALERT_WEBHOOK"
    return
  fi
  if [ -n "${JUDGE_ALERT_WEBHOOK_FILE:-}" ]; then
    alert_file "$JUDGE_ALERT_WEBHOOK_FILE"
    return
  fi
  local f value
  for f in .env.deploy .env; do
    [ -f "$f" ] || continue
    value="$(alert_line "$f" JUDGE_ALERT_WEBHOOK)"
    [ -n "$value" ] || value="$(alert_file "$(alert_line "$f" JUDGE_ALERT_WEBHOOK_FILE)")"
    if [ -n "$value" ]; then
      printf '%s' "$value"
      return
    fi
  done
}

alert() {
  local url text body
  url="$(alert_webhook)" || true
  [ -n "$url" ] || return 0
  case "$url" in
    https://*) ;;
    *) echo "alert: JUDGE_ALERT_WEBHOOK is not an https:// URL; not sent" >&2; return 0 ;;
  esac
  # JSON string: escape backslash and double quote, flatten newlines.
  text="$(printf '%s' "$1" | tr '\n\r\t' '   ' | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g')"
  body="{\"content\":\"$text\",\"text\":\"$text\"}"
  if command -v curl >/dev/null 2>&1; then
    printf 'url = "%s"\n' "$url" \
      | curl -fsS -m 15 -K - -H 'Content-Type: application/json' -d "$body" -o /dev/null \
      || echo "alert: webhook post failed" >&2
  elif command -v wget >/dev/null 2>&1; then
    printf '%s\n' "$url" \
      | wget -q -T 15 -O /dev/null --header='Content-Type: application/json' --post-data="$body" -i - \
      || echo "alert: webhook post failed" >&2
  else
    echo "alert: neither curl nor wget is installed; not sent" >&2
  fi
  return 0
}
