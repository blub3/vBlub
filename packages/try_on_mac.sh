#!/bin/bash
# Builds and tests vBlub on an Intel Mac, one step after the other, then makes the package.
# It downloads and installs nothing, opens no window, and changes nothing outside of this
# source tree but the result file and temporary files of the tests.
#
#   packages/try_on_mac.sh [--moltenvk FOLDER] [--openbios FOLDER] [--from STEP]
#
# --moltenvk  the unpacked release of MoltenVK 1.4.2, with MoltenVK/dynamic in it
# --openbios  a folder with openbios-ppc and openbios-source.tar.gz, as for make.py
# --from      begins with this step, after a stop. The steps are in STEPS below.
#
# The result is in ~/vblub-on-mac.txt. The script stops at the first fault that nobody
# expects. Control+C stops it at any time.

# The bash of macOS is 3.2, and has no `timeout`.
set -u
STARTED_IN=$PWD
cd "$(dirname "$0")/.." || exit 1
ROOT=$PWD
RESULT=$HOME/vblub-on-mac.txt
LOGS=$ROOT/target/on-mac
VERSION=$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)
# Those that have to work before a release come first. What depends on others comes later.
STEPS="build ppc jit machine state disk net usb input control vnc mcp radeon sandbox
  radeon-vulkan manager vblub app share package"
# No step should take so long, also on two cores. In seconds
LIMIT=5400
FREE_GB=15

# Nobody has run these on a Mac before, or they expect files that only other systems
# make. The guest cannot write into the shared folder yet, so they stop nothing. The last
# two are the processes of the two before them.
EXPECTED='^(disk::writing::|disk::kept::|confine::tests::(the_guest_can_write_with_the_sandbox|no_old_version_leaves_the_folder_with_the_sandbox|writer|waiting_writer)$)'

# Each test runs in the folder of its crate, so paths have to be whole.
whole() { case $1 in /*) echo "$1" ;; *) echo "$STARTED_IN/$1" ;; esac; }

moltenvk= openbios= from=build
while [ $# -gt 0 ]; do
  case $1 in
    --moltenvk | --openbios | --from)
      [ $# -gt 1 ] || { echo "$1 needs a value"; exit 2; }
      case $1 in
        --moltenvk) moltenvk=$(whole "$2") ;;
        --openbios) openbios=$(whole "$2") ;;
        --from) from=$2 ;;
      esac
      shift 2 ;;
    *) sed -n '2,/^$/s/^# \{0,1\}//p' "$ROOT/packages/try_on_mac.sh"; exit 2 ;;
  esac
done
case " $(echo $STEPS) " in *" $from "*) ;; *) echo "there is no step $from: $(echo $STEPS)"; exit 2 ;; esac

# The name of the person is nobody's business.
say() { printf '%s\n' "$*" | sed "s|$HOME|~|g" | tee -a "$RESULT"; }
stop() {
  say "STOPPED: $*"
  say "Please send the file $RESULT."
  exit 1
}

if [ "$from" = build ]; then : > "$RESULT"; fi
say "vBlub on a Mac, $(date '+%Y-%m-%d %H:%M'), from step $from"
[ "$(uname -s) $(uname -m)" = "Darwin x86_64" ] || stop "this is not an Intel Mac"
say "macOS $(sw_vers -productVersion), $(sysctl -n machdep.cpu.brand_string), $(($(sysctl -n hw.memsize) >> 30)) GB"
say "source: $(git log -1 --format='%h %s'), $(git status --porcelain --untracked-files=no | wc -l | tr -d ' ') changed files"

# Before anything long: is all there? Nothing may be downloaded.
command -v rustup > /dev/null || PATH=$HOME/.cargo/bin:$PATH
for tool in rustup cargo git python3 cc lipo; do
  command -v $tool > /dev/null || stop "$tool is missing"
done
export RUSTUP_AUTO_INSTALL=0 CARGO_NET_OFFLINE=true
rustup toolchain list | grep -q "^$VERSION-x86_64-apple-darwin" ||
  stop "Rust $VERSION is missing. 'rustup toolchain install' in $ROOT downloads it."
rustup target list --installed --toolchain "$VERSION" | grep -qx powerpc-unknown-linux-gnu ||
  stop "Rust's target powerpc-unknown-linux-gnu is missing. 'rustup toolchain install' in $ROOT downloads it."
cargo fetch --locked --offline --target x86_64-apple-darwin > /dev/null 2>&1 ||
  stop "crates are missing. 'cargo fetch --locked' in $ROOT downloads them."
free=$(df -g . | awk 'NR == 2 { print $4 }')
compiler=$(rustc -V 2>&1) || stop "Rust does not start: $compiler"
say "free: $free GB; $compiler"
[ "$free" -ge $FREE_GB ] || stop "less than $FREE_GB GB are free"
if [ -n "$moltenvk" ]; then
  library=$moltenvk/MoltenVK/dynamic/dylib/macOS/libMoltenVK.dylib
  [ -f "$library" ] || stop "there is no $library"
  # With it, no test of the graphics may leave itself out.
  export VBLUB_VULKAN=$library VBLUB_VULKAN_REQUIRED=1
else
  say "without --moltenvk, the tests of the graphics leave themselves out, and there is no package"
fi
if [ -n "$openbios" ]; then
  for file in openbios-ppc openbios-source.tar.gz; do
    [ -f "$openbios/$file" ] || stop "there is no $openbios/$file"
  done
else
  say "without --openbios, there is no package"
fi

mkdir -p "$LOGS" || exit 1
# Smaller files, and no second copy of everything
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_BUILD_JOBS=2 CARGO_TERM_COLOR=never
# macOS allows 256 open files. Tests run side by side in one process and need more. The
# programs of vBlub ask for more by themselves.
ulimit -Sn 4096 || stop "macOS does not allow 4096 open files"
# The Mac stays awake until this script ends.
caffeinate -i -w $$ &

running=
end_running() { [ -z "$running" ] || kill -- "-$running" 2> /dev/null; }
trap 'end_running; say "stopped by hand"; exit 130' INT TERM

# Runs a command with its output in a log. It gets a group of its own, so that nothing of
# it stays behind.
run() {
  local log=$1 start=$SECONDS status
  shift
  set -m
  nice -n 10 "$@" > "$log" 2>&1 < /dev/null &
  running=$!
  set +m
  while kill -0 "$running" 2> /dev/null; do
    if [ $((SECONDS - start)) -gt $LIMIT ]; then
      end_running
      echo "try_on_mac: took longer than $LIMIT seconds" >> "$log"
    fi
    sleep 1
  done
  wait "$running"
  status=$?
  running=
  took=$((SECONDS - start))
  return $status
}

fault() {
  say "$1: FAULT after $took s"
  say "--- the end of its log, $2"
  tail -n 80 "$2" | sed "s|$HOME|~|g" >> "$RESULT"
  stop "step $1. After a repair: packages/try_on_mac.sh --from $1, with the same folders"
}

try_crate() {
  local step=$1 log=$LOGS/$1.txt name=vblub-$1 failed real counts
  [ "$step" = vblub ] && name=vblub
  run "$log" cargo test --locked --offline --no-fail-fast -p "$name"
  local status=$?
  counts=$(awk '/^test result:/ { good += $4; bad += $6; left += $8 }
    END { printf "%d good, %d failed, %d left out", good, bad, left }' "$log")
  failed=$(sed -n 's/^test \(.*\) \.\.\. FAILED$/\1/p' "$log" | sort -u)
  if [ $status -eq 0 ]; then
    say "$step: $counts, $took s"
    return
  fi
  real=$(printf '%s\n' "$failed" | grep -vE "$EXPECTED" | grep .)
  # A test that ends its whole process has no line of its own.
  if [ -z "$failed" ] || [ -n "$real" ] || grep -qE 'signal: |could not compile|try_on_mac:' "$log"; then
    [ -z "$real" ] || say "failed: $(echo $real)"
    fault "$step" "$log"
  fi
  say "$step: $counts, $took s. Only tests that nobody has run on a Mac before:"
  printf '%s\n' "$failed" | sed 's/^/  /' | tee -a "$RESULT"
  # What each one said, without the long rest
  grep -A 6 "panicked at" "$log" | cut -c 1-300 | sed "s|$HOME|~|g" | head -n 400 >> "$RESULT"
}

is_on=
for step in $STEPS; do
  [ "$step" = "$from" ] && is_on=1
  [ -n "$is_on" ] || continue
  echo "$(date +%H:%M) $step ..."
  case $step in
    build)
      run "$LOGS/build.txt" cargo build --locked --offline --workspace --all-targets || fault build "$LOGS/build.txt"
      say "build: good, $took s, $(grep -c '^warning' "$LOGS/build.txt") warnings" ;;
    package)
      if [ -z "$moltenvk" ] || [ -z "$openbios" ]; then
        say "package: left out"
        continue
      fi
      run "$LOGS/package.txt" python3 packages/make.py --moltenvk "$moltenvk" --openbios "$openbios" ||
        fault package "$LOGS/package.txt"
      say "package: good, $took s"
      say "$(grep 'MB$' "$LOGS/package.txt")" ;;
    *) try_crate "$step" ;;
  esac
done
say "DONE, $(date '+%H:%M'). Please send the file $RESULT."
