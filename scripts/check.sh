#!/usr/bin/env bash
# The CI gates, run locally. The git hooks in scripts/hooks/ call this, and so
# can you:
#
#   scripts/check.sh [group...]              the working tree as it stands
#   scripts/check.sh --at <rev> [group...]   exactly <rev> (a commit or a tree)
#   scripts/check.sh --at <rev> --staged     the groups the index touches
#   scripts/check.sh --at <rev> --since <base>
#                                            sqlx and test if <base>..<rev>
#                                            touches Rust, e2e if it touches
#                                            web/, and lint; every group if
#                                            the gates changed
#
# With no groups, every group runs. The hooks use --at: pre-commit checks the
# staged tree (`git write-tree`), pre-push the tip of each ref being pushed,
# against what the remote already has (--since). That runs
# in a scratch worktree under .git/, so what is checked is exactly what is
# committed or pushed: no unstaged edit, untracked file or other branch's state
# can make it pass. The worktree shares target/ and .tools with this clone,
# keeps its own node_modules, and gets .env.example as its .env, as CI does.
#
# Groups:
#   rust   cargo fmt --check, clippy on every target with warnings denied,
#          then on the libraries and binaries alone (the features that ship)
#   sqlx   migrations applied, then the committed .sqlx data matches the SQL
#   test   cargo test --workspace
#   web    Biome (web/ and judge-config's page), oxlint with the Solid 2
#          rules, tsc over the browser suite's specs, then tsc + vite build
#   e2e    the browser suite (web/e2e, Playwright): the page on Vite's dev
#          server in Chromium, every backend call answered by the specs. It
#          needs no judgebot and no database, serves on 127.0.0.1:5183
#          (E2E_PORT; 5184 under --at), and needs the browser installed once:
#          `npx --prefix web playwright install chromium`
#   site   Biome, astro check, the build, lychee over its internal links
#   lint   cargo deny, cargo machete, taplo, typos, shellcheck, actionlint,
#          hadolint, the icon's copies, pg_dump's major vs the db image's,
#          web/ and site/'s versions vs the crates', the stub locale only in
#          dev-dependencies, the Rust and Node versions vs the Dockerfile's,
#          docker compose config
# sqlx and test need Postgres (DATABASE_URL, else the one in .env), and take
# turns with any other sqlx or test run on the same server (one_run_per_cluster).
#
# Every step in the chosen groups runs even when an earlier one fails, and the
# failures are listed at the end. Linters come from scripts/tools.sh.
set -uo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root" || exit 1

ALL_GROUPS=(rust sqlx test web e2e site lint)
failed=()

bold() { printf '\033[1m%s\033[0m\n' "$*"; }

# DATABASE_URL from the environment, else from .env. Only that variable: the
# tests must see the environment CI gives them, not a developer's .env.
database_url() {
  if [ -z "${DATABASE_URL:-}" ] && [ -f "$1/.env" ]; then
    DATABASE_URL="$(sed -nE 's/^(export[[:space:]]+)?DATABASE_URL=//p' "$1/.env" | tail -n1)"
    DATABASE_URL="${DATABASE_URL%\"}"
    DATABASE_URL="${DATABASE_URL#\"}"
    DATABASE_URL="${DATABASE_URL%\'}"
    DATABASE_URL="${DATABASE_URL#\'}"
  fi
  if [ -n "${DATABASE_URL:-}" ]; then export DATABASE_URL; fi
}

# The groups a list of changed paths (one per line) touches, always with lint.
groups_for() {
  local rust=0 web=0 site=0 path
  while IFS= read -r path; do
    case "$path" in
      # judge-config's page: compiled in, and linted with web's Biome.
      crates/configure/ui/*) rust=1 web=1 ;;
      # Compiled in: include_str!/build.rs inputs and the sqlx offline data.
      crates/* | Cargo.toml | Cargo.lock | rust-toolchain.toml | .sqlx/* | data/* | judge.example.toml) rust=1 ;;
      web/*) web=1 ;;
      site/* | docs/* | README.md | CONTRIBUTING.md | CHANGELOG.md | SECURITY.md) site=1 ;;
      biome.json) web=1 site=1 ;;
    esac
  done
  if [ $rust = 1 ]; then echo rust; fi
  if [ $web = 1 ]; then echo web; fi
  if [ $site = 1 ]; then echo site; fi
  echo lint
}

# --at <rev> [args...]: check out <rev> in the scratch worktree and run that
# revision's own check.sh there (the gates as the pushed commit defines them).
run_at() {
  local rev=$1 common wt lock
  shift
  common="$(git rev-parse --path-format=absolute --git-common-dir)" || exit 1
  # Git exports these to hooks (GIT_INDEX_FILE to pre-commit, GIT_DIR from a
  # linked worktree). Left set, every `git -C "$wt"` below would act on the
  # caller's index and HEAD instead of the scratch worktree's.
  unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_PREFIX GIT_COMMON_DIR
  wt="$common/judgebot-check"
  lock="$common/judgebot-check.lock"
  if ! mkdir "$lock" 2> /dev/null; then
    echo "another check is using $wt (remove $lock if none is)" >&2
    exit 1
  fi
  # shellcheck disable=SC2064 # expand now: the paths are fixed
  trap "rmdir '$lock'" EXIT

  if [ ! -e "$wt/.git" ]; then
    git worktree prune
    git worktree add --detach --force -q "$wt" HEAD || exit 1
  fi
  if [ "$(git cat-file -t "$rev")" = tree ]; then
    git -C "$wt" checkout --detach --force -q HEAD || exit 1
    git -C "$wt" read-tree -u --reset "$rev" || exit 1
  else
    git -C "$wt" checkout --detach --force -q "$rev" || exit 1
  fi
  git -C "$wt" clean -fdq
  if [ -e "$root/.tools" ]; then ln -sfn "$root/.tools" "$wt/.tools"; fi
  # Its own node_modules (Vite resolves a symlinked one to a path outside the
  # project and the Astro build breaks), reinstalled only when the lockfile
  # changes. `git clean` above keeps them: they are ignored.
  local d stamp
  for d in web site; do
    # The lockfile's blob id in <rev>, a commit or a tree alike.
    stamp="$(git rev-parse "$rev:$d/package-lock.json" 2> /dev/null)"
    if [ -L "$wt/$d/node_modules" ]; then rm "$wt/$d/node_modules"; fi
    if [ "$(cat "$wt/$d/node_modules/.lock-stamp" 2> /dev/null)" != "$stamp" ]; then
      echo "npm ci in the check worktree's $d/" >&2
      npm --prefix "$wt/$d" ci --prefer-offline --no-audit --no-fund --loglevel=error > /dev/null || exit 1
      echo "$stamp" > "$wt/$d/node_modules/.lock-stamp"
    fi
  done
  if [ -f "$wt/.env.example" ]; then cp "$wt/.env.example" "$wt/.env"; fi
  if [ -f "$wt/.env.deploy.example" ]; then cp "$wt/.env.deploy.example" "$wt/.env.deploy"; fi
  if [ ! -x "$wt/scripts/check.sh" ]; then
    echo "$rev has no scripts/check.sh (it predates the gates); nothing to run" >&2
    exit 1
  fi

  database_url "$root"
  # The browser suite's server, off the port a run in the checkout itself
  # uses (5183), so a hook and `scripts/check.sh e2e` can run at once.
  export E2E_PORT="${E2E_PORT:-5184}"
  # One target dir: dependencies are built once for both trees.
  CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target}" "$wt/scripts/check.sh" "$@"
}

if [ "${1:-}" = "--at" ]; then
  if [ -z "${2:-}" ]; then
    echo "usage: scripts/check.sh --at <rev> [--staged | --since <base> | group...]" >&2
    exit 2
  fi
  rev="$2"
  shift 2
  if [ "${1:-}" = "--staged" ]; then
    # Deletions and both sides of a rename count: removing a file can break
    # the build as surely as editing one.
    groups=()
    while IFS= read -r g; do
      groups+=("$g")
    done < <(git diff --cached --name-only --no-renames --diff-filter=ACMRD | groups_for)
    set -- "${groups[@]}"
    # A commit is checked offline where it can be; pre-push fetches.
    export CHECK_OFFLINE=1
  elif [ "${1:-}" = "--since" ]; then
    if [ -z "${2:-}" ]; then
      echo "usage: scripts/check.sh --at <rev> --since <base>" >&2
      exit 2
    fi
    # A push: <base> passed these gates already, so only what changed since
    # needs them. Changed Rust also gets the migrations, the .sqlx check and
    # the tests, which the staged check leaves to this.
    groups=()
    changed="$(git diff --name-only --no-renames "$2" "$rev")" || exit 1
    tests=0
    all=0
    e2e=0
    while IFS= read -r path; do
      case "$path" in
        # Read by tests at run time, not compiled in: gold.rs loads the gold
        # set, roles.rs holds the judgebot service's command line to its own.
        eval/* | docker-compose.yml) tests=1 ;;
        # The page the browser suite drives, and the suite.
        web/*) e2e=1 ;;
        # The gates themselves, the tool versions they run (lychee is site's)
        # and CI's calls to them.
        scripts/check.sh | scripts/tools.sh | .github/workflows/*) all=1 ;;
      esac
    done <<< "$changed"
    if [ $tests = 1 ]; then changed="$changed"$'\n'"crates/"; fi
    if [ $all = 1 ]; then
      groups=("${ALL_GROUPS[@]}")
    else
      # rust, web and site already ran in pre-commit on each commit's own
      # staged tree (not on rebased or --no-verify ones; CI covers those), so a push only adds what pre-commit leaves out: sqlx and
      # test (when Rust changed), the browser suite (when web/ changed) and
      # lint. CI still runs everything.
      while IFS= read -r g; do
        case "$g" in
          rust) groups+=(sqlx test) ;;
          lint) groups+=(lint) ;;
        esac
      done < <(groups_for <<< "$changed")
      if [ $e2e = 1 ]; then groups+=(e2e); fi
    fi
    # <rev> runs its own check.sh (run_at), and one from before the browser
    # suite refuses the group by name: a push of an older ref leaves it out.
    if ! git cat-file -e "$rev:web/playwright.config.ts" 2> /dev/null; then
      kept=()
      for g in "${groups[@]}"; do
        if [ "$g" != e2e ]; then kept+=("$g"); fi
      done
      groups=("${kept[@]}")
    fi
    set -- "${groups[@]}"
  fi
  run_at "$rev" "$@"
  exit $?
fi

# step <name> <command...>: run it, and remember the name if it fails.
step() {
  local name=$1
  shift
  bold "==> $name"
  if ! "$@"; then
    failed+=("$name")
  fi
}

need_node_modules() {
  if [ ! -d "$1/node_modules" ]; then
    echo "$1/node_modules is missing: run \`npm --prefix $1 ci\`" >&2
    return 1
  fi
}

# DATABASE_URL's host and port (5432 when it names none), space-separated;
# the host is empty for a form this does not parse (a socket, ?host=).
db_server() {
  local rest host port
  rest="${DATABASE_URL#*://}"
  rest="${rest##*@}"
  rest="${rest%%[/?]*}"
  host="${rest%:*}"
  port="${rest##*:}"
  if [ "$port" = "$rest" ]; then port=5432; fi
  echo "$host $port"
}

need_database() {
  database_url "$root"
  if [ -z "${DATABASE_URL:-}" ]; then
    echo "DATABASE_URL is not set (see .env.example)" >&2
    return 1
  fi
  # A quick reachability probe for the common host:port form; anything it
  # cannot parse (a socket, IPv6, ?host=) is left for cargo to report.
  local host port
  read -r host port <<< "$(db_server)"
  case "$host" in "" | *[\[\]]*) return 0 ;; esac
  if ! (exec 3<> "/dev/tcp/$host/$port") 2> /dev/null; then
    echo "Postgres is not reachable at $host:$port: \`docker compose up -d db\`" >&2
    return 1
  fi
}

tools_ready() {
  scripts/tools.sh install > /dev/null || return 1
  PATH="$(scripts/tools.sh path):$PATH"
  export PATH
}

group_rust() {
  step "cargo fmt" cargo fmt --all --check
  # `-D warnings` as a clippy argument rather than RUSTFLAGS, which would
  # change every crate's fingerprint and rebuild the world for `cargo build`.
  step "cargo clippy" env SQLX_OFFLINE=true cargo clippy --workspace --all-targets --quiet -- -D warnings
  # The test targets' dev-dependencies turn on judge-core's stub locale for the
  # whole build, so the clippy above never sees the code without it: this one
  # checks the libraries and binaries as a release builds them (D35).
  step "cargo clippy (shipped features)" env SQLX_OFFLINE=true cargo clippy --workspace --quiet -- -D warnings
}

group_sqlx() {
  if ! need_database; then
    failed+=("sqlx (no database)")
    return
  fi
  if ! cargo sqlx --version > /dev/null 2>&1; then
    echo "sqlx-cli is missing: see CONTRIBUTING.md" >&2
    failed+=("sqlx (no sqlx-cli)")
    return
  fi
  # As CI does, against a database built from this tree's migrations alone:
  # judgebot_check on the same server, dropped and re-created each run, so a
  # branch's migration never lands in the development database.
  local base query check
  base="${DATABASE_URL%%\?*}"
  query="${DATABASE_URL#"$base"}"
  check="${base%/*}/judgebot_check$query"
  step "migrations (judgebot_check)" env DATABASE_URL="$check" \
    cargo sqlx database reset -y --source crates/bot/migrations
  step ".sqlx is in sync" env DATABASE_URL="$check" \
    cargo sqlx prepare --check --workspace -- --all-targets
}

group_test() {
  if ! need_database; then
    failed+=("test (no database)")
    return
  fi
  # Offline, like clippy: the queries compile against the committed .sqlx data
  # (which the sqlx group proves current), not against whatever schema
  # DATABASE_URL happens to hold. CI's database is empty, and compiling online
  # there fails every query. The tests still need the server: #[sqlx::test]
  # creates and migrates its own throwaway databases off DATABASE_URL.
  step "cargo test" env SQLX_OFFLINE=true cargo test --workspace --quiet
}

group_web() {
  if ! need_node_modules web; then
    failed+=("web (no node_modules)")
    return
  fi
  step "web: biome, oxlint" npm --prefix web run --silent lint
  step "judge-config page: biome" web/node_modules/.bin/biome check crates/configure/ui
  step "web: tsc (browser suite)" npm --prefix web run --silent check:e2e
  step "web: tsc + build" npm --prefix web run --silent build
}

group_e2e() {
  if ! need_node_modules web; then
    failed+=("e2e (no node_modules)")
    return
  fi
  step "web: browser suite" npm --prefix web run --silent e2e
}

group_site() {
  if ! need_node_modules site; then
    failed+=("site (no node_modules)")
    return
  fi
  step "site: biome" npm --prefix site run --silent lint
  step "site: astro check" npm --prefix site run --silent check
  step "site: build" npm --prefix site run --silent build -- --silent
  # The pages link to <base>/…, so lychee's root holds dist under the base's
  # name (the one the build used: SITE_BASE, else the root).
  local base links
  base="${SITE_BASE:-/}"
  base="/${base#/}"
  base="${base%/}"
  links="$(mktemp -d)"
  if [ -z "$base" ]; then
    ln -s "$root/site/dist" "$links/root"
  else
    mkdir -p "$links/root$(dirname "$base")"
    ln -s "$root/site/dist" "$links/root$base"
  fi
  step "site: links" lychee --offline --include-fragments --index-files index.html \
    --root-dir "$links/root" --no-progress 'site/dist/**/*.html'
  rm -rf "$links"
}

# Whether a file opens with the PNG signature and an IHDR chunk, where
# png_size reads.
is_png() {
  [ "$(head -c 16 "$1" | od -An -tx1 | tr -d ' \n')" = 89504e470d0a1a0a0000000d49484452 ]
}

# A PNG's width and height from its IHDR chunk, as `WxH`.
png_size() {
  od -An -j16 -N8 -tu1 "$1" |
    awk 'NF { printf "%dx%d\n", $1*16777216 + $2*65536 + $3*256 + $4, $5*16777216 + $6*65536 + $7*256 + $8 }'
}

# The image's pg_dump (Dockerfile ARG PG_MAJOR) must be the major of the
# compose `db` image (pgvector/pgvector:<release>-pgNN-<debian>@<digest>): pg_dump refuses a newer server,
# so a db bumped alone makes every backup fail, and the backup service only
# finds out at runtime, on the operator's host. Equal rather than "at least",
# so the two are bumped together on purpose.
check_pg_major() {
  local built served
  built="$(sed -nE 's/^ARG PG_MAJOR=([0-9]+)$/\1/p' Dockerfile)"
  served="$(sed -nE 's#^ *image: pgvector/pgvector:([0-9.]+-)?pg([0-9]+)(-[a-z]+)?(@sha256:[0-9a-f]{64})?$#\2#p' docker-compose.yml)"
  if [ -z "$built" ] || [ -z "$served" ]; then
    echo "PG_MAJOR in Dockerfile (${built:-not found}) or the db image in docker-compose.yml (${served:-not found}) is missing" >&2
    return 1
  fi
  if [ "$built" != "$served" ]; then
    echo "Dockerfile PG_MAJOR=$built, but docker-compose.yml's db is Postgres $served: bump them together" >&2
    return 1
  fi
}

# judge-core's `stub-locale` feature makes the test-only stub locale a Locale
# variant (D35). Only a [dev-dependencies] table may turn it on, so the
# workspace's graph without dev-dependencies, as a release build resolves it,
# must not have it: that catches a [dependencies] table, another crate's
# [features] and a `default` in judge-core's own. Nor may the image's build or a
# workflow ask for it, by name or with --all-features.
check_stub_locale() {
  local tree found
  tree="$(cargo tree --workspace --quiet -e features,no-dev -i judge-core)" || {
    echo "cargo tree could not resolve the workspace's features" >&2
    return 1
  }
  if grep -q stub-locale <<< "$tree"; then
    echo "a build without dev-dependencies turns on judge-core/stub-locale:" >&2
    grep stub-locale <<< "$tree" >&2
    return 1
  fi
  found="$(grep -nE -e '--all-features|stub-locale' Dockerfile .github/workflows/*.yml || true)"
  if [ -n "$found" ]; then
    echo "a release build or a workflow asks for judge-core/stub-locale:" >&2
    echo "$found" >&2
    return 1
  fi
}

# The Rust and Node versions the image builds with (Dockerfile) are the ones
# CI checks with and contributors pin: rust-toolchain.toml, Cargo.toml's
# rust-version and every workflow toolchain / node-version line. Dependabot's
# docker updates bump the Dockerfile alone, so a bump that missed a copy would
# pass CI on the old version while the image shipped the new one.
check_toolchains() {
  local ok=0 rust node v found
  rust="$(sed -nE 's/^FROM rust:([0-9]+\.[0-9]+)-.*/\1/p' Dockerfile)"
  node="$(sed -nE 's/^FROM node:([0-9]+)-.*/\1/p' Dockerfile)"
  if [ -z "$rust" ] || [ -z "$node" ]; then
    echo "the rust (${rust:-not found}) or node (${node:-not found}) image in Dockerfile is missing" >&2
    return 1
  fi
  v="$(sed -nE 's/^channel = "([^"]*)"$/\1/p' rust-toolchain.toml)"
  if [ "$v" != "$rust" ]; then
    echo "rust-toolchain.toml channel is ${v:-not found}, but Dockerfile builds with rust:$rust" >&2
    ok=1
  fi
  v="$(sed -nE 's/^rust-version = "([^"]*)"$/\1/p' Cargo.toml)"
  if [ "$v" != "$rust" ]; then
    echo "Cargo.toml rust-version is ${v:-not found}, but Dockerfile builds with rust:$rust" >&2
    ok=1
  fi
  found="$(grep -nE '^ *toolchain: ' .github/workflows/*.yml | grep -vE "toolchain: [\"']${rust}[\"'] *(#.*)?$" || true)"
  if [ -n "$found" ]; then
    echo "a workflow toolchain is not \"$rust\", quoted (YAML reads an unquoted 1.100 as 1.1; Dockerfile's rust:$rust):" >&2
    echo "$found" >&2
    ok=1
  fi
  found="$(grep -nE '^ *node-version: ' .github/workflows/*.yml | grep -vE "node-version: ([\"']?)${node}\\1 *(#.*)?$" || true)"
  if [ -n "$found" ]; then
    echo "a workflow node-version is not $node (Dockerfile's node:$node):" >&2
    echo "$found" >&2
    ok=1
  fi
  return "$ok"
}

# The icon's copies (CLAUDE.md, "The icon"): each is a PNG, and each set is
# byte-identical and of the size it is meant to be. Whether a copy was scaled from the original by
# whole multiples is left to the regeneration procedure; checking it needs a
# PNG decoder.
check_icons() {
  local ok=0 set size files first f
  for set in \
    "512 assets/icon.png site/src/assets/icon.png site/public/icon.png" \
    "32 site/public/favicon.png web/public/favicon.png" \
    "192 site/public/apple-touch-icon.png web/public/apple-touch-icon.png"; do
    read -r size files <<< "$set"
    read -r first _ <<< "$files"
    for f in $files; do
      if [ ! -f "$f" ]; then
        echo "$f is missing" >&2
        ok=1
      elif ! is_png "$f"; then
        echo "$f is not a PNG" >&2
        ok=1
      elif [ "$(png_size "$f")" != "${size}x${size}" ]; then
        echo "$f is $(png_size "$f"), not ${size}x${size}" >&2
        ok=1
      elif [ -f "$first" ] && ! cmp -s "$first" "$f"; then
        echo "$f differs from $first: regenerate every copy from assets/icon.png" >&2
        ok=1
      fi
    done
  done
  return "$ok"
}

group_lint() {
  # A commit uses the advisory database already fetched (pre-push refreshes
  # it), so committing works offline.
  # A clone that never fetched it fetches once here.
  if [ "${CHECK_OFFLINE:-0}" = 1 ] && [ -d "${CARGO_HOME:-$HOME/.cargo}/advisory-dbs" ]; then
    step "cargo deny" cargo deny --offline --log-level error check
  else
    step "cargo deny" cargo deny --log-level error check
  fi
  step "cargo machete" cargo machete
  step "taplo" env RUST_LOG=warn taplo fmt --check
  step "typos" typos
  step "shellcheck" shellcheck scripts/*.sh scripts/hooks/* proxy/*.sh
  step "actionlint" actionlint
  step "hadolint" hadolint Dockerfile
  step "icons" check_icons
  step "stub locale" check_stub_locale
  step "pg_dump major" check_pg_major
  step "toolchains" check_toolchains
  step "versions" scripts/release-version.sh
  # docker-compose.yml names .env as an env_file, and the tunnel and backup
  # profiles .env.deploy. The --at worktree has the examples there, as CI's
  # compose job does; a plain run uses yours. The public profile reads
  # neither, and parses with JUDGE_DOMAIN unset (its container refuses then).
  if ! command -v docker > /dev/null; then
    echo "docker not found: compose config not checked" >&2
  elif [ ! -f .env ]; then
    echo "no .env: compose config not checked" >&2
  else
    step "compose config" docker compose config --quiet
    if [ -f .env.deploy ]; then
      step "compose config (profiles)" docker compose --profile public --profile tunnel --profile backup config --quiet
    else
      step "compose config (public)" docker compose --profile public config --quiet
      echo "no .env.deploy: the tunnel and backup profiles not checked" >&2
    fi
  fi
}

if [ $# -gt 0 ]; then
  groups=("$@")
else
  groups=("${ALL_GROUPS[@]}")
fi
for g in "${groups[@]}"; do
  case "$g" in
    rust | sqlx | test | web | e2e | site | lint) ;;
    *)
      echo "unknown group: $g (one of: ${ALL_GROUPS[*]})" >&2
      exit 2
      ;;
  esac
done

# target/ grows without bound (every profile or toolchain change orphans a
# build), so say so once it is large. `du` on a big tree is slow: give up
# after 5 s rather than delay the gates.
warn_target_size() {
  local kb
  kb="$(timeout 5 du -sk "${CARGO_TARGET_DIR:-$root/target}" 2> /dev/null | cut -f1)" || return 0
  if [ "${kb:-0}" -gt 104857600 ]; then
    echo "note: target/ is over 100 GB; scripts/clean-target.sh reclaims it" >&2
  fi
}
warn_target_size

if ! tools_ready; then
  echo "could not install the linters (scripts/tools.sh install)" >&2
  exit 1
fi

# One sqlx or test group at a time per Postgres cluster, across every checkout
# and process on this machine. #[sqlx::test] names each throwaway database
# after the test's path alone, so two runs of the suite on one cluster drop
# and recreate each other's databases mid-test ("database ... does not exist",
# "duplicate key ... pg_database_datname_index"); the sqlx group resets the
# one judgebot_check database. A lock file per host and port makes a second
# run wait its turn (up to CLUSTER_WAIT seconds) instead of failing the first.
# It holds for the whole group: cargo's children inherit the descriptor, and
# all of them have exited when the group returns. Where flock(1) is missing
# (macOS), a directory stands in for it.
CLUSTER_WAIT=900

one_run_per_cluster() {
  local group=$1 host port lock waited=0
  database_url "$root"
  if [ -z "${DATABASE_URL:-}" ]; then
    "group_$group"
    return
  fi
  read -r host port <<< "$(db_server)"
  lock="${XDG_RUNTIME_DIR:-/tmp}"
  lock="${lock%/}/judgebot-pg-$(printf '%s-%s' "${host:-local}" "$port" | tr -c 'A-Za-z0-9.-' '_').lock"
  if command -v flock > /dev/null 2>&1; then
    exec 9>> "$lock" || {
      failed+=("$group (cannot open $lock)")
      return
    }
    if ! flock -n 9; then
      echo "waiting for another test run on ${host:-local}:$port ($lock)" >&2
      if ! flock -w "$CLUSTER_WAIT" 9; then
        echo "another test run on ${host:-local}:$port held $lock for ${CLUSTER_WAIT} s" >&2
        exec 9>&-
        failed+=("$group (another test run on ${host:-local}:$port)")
        return
      fi
    fi
    "group_$group"
    exec 9>&-
  else
    until mkdir "$lock.d" 2> /dev/null; do
      if [ "$waited" -eq 0 ]; then
        echo "waiting for another test run on ${host:-local}:$port ($lock.d; remove it if none is running)" >&2
      fi
      if [ "$waited" -ge "$CLUSTER_WAIT" ]; then
        echo "another test run on ${host:-local}:$port held $lock.d for ${CLUSTER_WAIT} s" >&2
        failed+=("$group (another test run on ${host:-local}:$port)")
        return
      fi
      sleep 1
      waited=$((waited + 1))
    done
    # shellcheck disable=SC2064 # expand now: the path is fixed
    trap "rmdir '$lock.d' 2> /dev/null" EXIT
    "group_$group"
    rmdir "$lock.d"
    trap - EXIT
  fi
}

for g in "${groups[@]}"; do
  case "$g" in
    sqlx | test) one_run_per_cluster "$g" ;;
    *) "group_$g" ;;
  esac
done

if [ ${#failed[@]} -gt 0 ]; then
  echo
  bold "failed:"
  printf '  %s\n' "${failed[@]}"
  exit 1
fi
bold "all checks passed (${groups[*]})"
