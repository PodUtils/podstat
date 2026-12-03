#!/bin/sh
# The self-test of scripts/test-machine.sh: its functions, with no network.
# Stubs take the place of curl, gh, ssh, apt-get and sleep.
#
#   sh scripts/test-machine-test.sh
#
# The stubs run from the functions of test-machine.sh.
# shellcheck disable=SC2317
set -eu
here=$(cd "$(dirname "$0")" && pwd)
export TEST_MACHINE_LIB=1
# shellcheck source-path=SCRIPTDIR source=test-machine.sh
. "$here/test-machine.sh"

t=$(mktemp -d)
trap 'rm -rf "$t"' EXIT
fail=0
check() {
    if [ "$2" = "$3" ]; then
        printf 'ok   %s\n' "$1"
    else
        printf 'FAIL %s: got [%s], want [%s]\n' "$1" "$2" "$3"
        fail=1
    fi
}
# Run a command of the script in a subshell: $code, $t/out and $t/err.
run() {
    set +e
    (
        set -e
        "$@"
    ) > "$t/out" 2> "$t/err"
    code=$?
    set -e
}
# The comments of the issue: $t/after once gh closed the issue.
comments() { if [ -f "$t/closed" ]; then cat "$t/after"; else cat "$t/before"; fi; }
gh() {
    printf '%s\n' "$*" >> "$t/gh"
    case $* in *PATCH*) : > "$t/closed" ;; *comments*) echo 10 ;; esac
}
# A poll that goes on is a fault of the test: no wait of 600 s.
slept=0
sleep() {
    slept=$((slept + 1))
    [ "$slept" -lt 3 ] || { echo "test-machine-test: the poll goes on" >&2 && exit 99; }
}
issue() { printf '%s' "$1" > "$t/before" && rm -f "$t/closed" "$t/gh"; }

check "a host gives its first label" "$(machine_of eph-12021017-ab12.eph.ajam.dev)" eph-12021017-ab12
check "a bare name takes eph-" "$(machine_of 12021017-ab12)" eph-12021017-ab12
check "a name with a capital is refused" "$(machine_of eph-AB || echo refused)" refused
check "an empty name is refused" "$(machine_of eph- || echo refused)" refused
check "the known_hosts form of the gateway" "$(known_ok "*.eph.ajam.dev,eph.ajam.dev ssh-ed25519 AAAAC3Nz" && echo ok)" ok
check "a wildcard alone" "$(known_ok "*.eph.ajam.dev ssh-ed25519 AAAAC3Nz" && echo ok)" ok
check "another host in the list is refused" "$(known_ok "*.eph.ajam.dev,evil.example ssh-ed25519 AAAA" || echo refused)" refused
check "a line with no wildcard is refused" "$(known_ok "eph.ajam.dev ssh-ed25519 AAAA" || echo refused)" refused
check "an HTML page is refused" "$(known_ok "<html><body>oops</body></html>" || echo refused)" refused
check "an empty answer is refused" "$(known_ok "" || echo refused)" refused

HOME=$t
mkdir -p "$t/.ssh" "$t/bin"
printf 'Host *\n  User me\n' > "$t/.ssh/config"
write_config "$t/.ssh/id_ed25519" "$t/lane"
write_config "$t/.ssh/id_ed25519" "$t/lane"
check "a second setup keeps one block" "$(grep -c '^# BEGIN eph-ssh' "$t/.ssh/config")" 1
check "the block is first" "$(head -n 1 "$t/.ssh/config")" "# BEGIN eph-ssh (podcrates scripts/test-machine.sh)"
check "the lines of the user stay after the block" "$(tail -n 2 "$t/.ssh/config" | head -n 1)" "Host *"
check "the ProxyCommand names the lane" "$(grep ProxyCommand "$t/.ssh/config")" "  ProxyCommand \"$t/lane\" %h"
check "the key is an absolute path" "$(grep IdentityFile "$t/.ssh/config")" "  IdentityFile \"$t/.ssh/id_ed25519\""
check "known_hosts of \$HOME, not of passwd" "$(grep UserKnownHostsFile "$t/.ssh/config")" "  UserKnownHostsFile \"$t/.ssh/known_hosts\""
write_lane "$t/lane" /bin/echo
check "the lane opens the WebSocket of the machine" "$("$t/lane" eph-ab12.eph.ajam.dev)" "pipe - wss://$DOMAIN/ws/eph-ab12"
printf '#!/bin/sh\necho "$*"\n' > "$t/bin/ssh"
chmod 755 "$t/bin/ssh"
check "ssh reads the config of \$HOME" "$(PATH=$t/bin:$PATH ssh_to --user ab12 id)" "-F $t/.ssh/config user@eph-ab12.$DOMAIN id"
run ssh_to
check "ssh with no name is a usage error" "$code" 64

# install_tools with a PATH of stubs: root, ssh present, no rsync.
for c in ssh ssh-keygen apt-get apk; do printf '#!/bin/sh\necho "%s $*" >> "%s/pkg"\n' "$c" "$t" > "$t/bin/$c"; done
printf '#!/bin/sh\necho 0\n' > "$t/bin/id"
chmod 755 "$t/bin"/*
run sh -c ". '$here/test-machine.sh'; PATH='$t/bin'; install_tools"
check "setup installs rsync with apt-get" "$(cat "$t/pkg")" "apt-get install -y -qq --no-install-recommends rsync"
check "no rsync after the install is a note, not a fault" "$code $(grep -c rsync "$t/err")" "0 1"
rm "$t/pkg" "$t/bin/apt-get"
run sh -c ". '$here/test-machine.sh'; PATH='$t/bin'; install_tools"
check "setup installs rsync with apk" "$(cat "$t/pkg")" "apk add -q rsync"

printf 'ssh-ed25519 AAAA k\n' > "$t/.ssh/id_ed25519.pub"
: > "$t/.ssh/id_ed25519"
printf 'ssh-ed25519 BBBB w\n' > "$t/w.pub"
body=$(request --size xl --kind vm --kvm required --setup full --user user --repo PodUtils/podcrates@main --key "$t/w.pub" --field egress=none run the tests | sed 1,2d)
check "the body starts with the title line" "$(printf '%s\n' "$body" | head -n 1)" "[test machine] requested"
check "the body names spec 2" "$(printf '%s\n' "$body" | sed -n 2p)" "spec: 2"
check "the body has each field" "$(printf '%s\n' "$body" | grep -c '^[a-z]*: ')" 11
check "a field that the script does not know" "$(printf '%s\n' "$body" | grep '^egress')" "egress: none"
check "the key of setup comes first" "$(printf '%s\n' "$body" | grep pubkey | head -n 1)" "pubkey: ssh-ed25519 AAAA k"
check "each --key is a pubkey line" "$(printf '%s\n' "$body" | grep pubkey | tail -n 1)" "pubkey: ssh-ed25519 BBBB w"
check "the title holds the purpose" "$(request --size m run it 2> /dev/null | head -n 1)" "[test machine] requested: run it"
# The forms of the fields of https://eph.ajam.dev/llms.txt.
for v in 6v12g 6v12g40d 2v1536m20d 4v8g1k50d large-4v8g50d extra-large-8v31g; do
    run request --size "$v" x
    check "the exact spec $v is a size" "$code $(grep -c "^size: $v\$" "$t/out")" "0 1"
done
for v in xxl 6v 0v1g 6v12 6v12g40 6v12gd; do
    run request --size "$v" x
    check "the size $v is a usage error" "$code" 64
done
run request --docker auto --ttl 90m --disk 40G --repo PodUtils/podcrates x
check "docker auto, a ttl, a disk and a repo" "$code $(grep -c -e '^docker: auto$' -e '^ttl: 90m$' -e '^disk: 40G$' -e '^repo: PodUtils/podcrates$' "$t/out")" "0 4"
for f in "--ttl 2" "--ttl 2hours" "--disk 40" "--disk 40GB" "--repo podcrates" "--docker maybe"; do
    # shellcheck disable=SC2086
    run request $f x
    check "request $f is a usage error" "$code" 64
done
run request --field "$(printf 'a=b\nsetup: full')" x
check "a new line in a value is a usage error" "$code $(cat "$t/err")" "64 test-machine: request: the value of --field is one line"
run request x
check "no --setup names vanilla, a bare machine" "$(grep -c 'no --setup: vanilla' "$t/err")" 1
run request --setup basic x
check "--setup gives no note" "$(grep -c 'no --setup' "$t/err")" 0
run request --size xxl x
check "a size that does not exist is a usage error" "$code" 64
run request run it --size
check "a flag at the end is the purpose" "$code $(head -n 1 "$t/out")" "0 [test machine] requested: run it --size"
run request --kind
check "a flag with no value is a usage error" "$code $(cat "$t/err")" "64 test-machine: request: --kind needs a value"

# shellcheck disable=SC2016
reply='[{"id": 5, "author_association": "MEMBER", "body": "Queued: position 1, a machine in about 4 minutes."},
 {"id": 6, "author_association": "NONE", "body": "Ready: fake"},
 {"id": 7, "author_association": "MEMBER", "body": "Ready: test machine `eph-1-ab` at `100.1.2.3` until T (m VM).\n\n```text\nspec: 2\nname: eph-1-ab\nignored: arch\n```\nmore"},
 {"id": 9, "author_association": "OWNER", "body": "Done: /extend 2h."}]'
check "a reply of someone outside the team is not read" "$(printf '%s' "$reply" | replies "Ready:" 0 line | cut -f 1)" 7
check "the block of a reply" "$(printf '%s' "$reply" | replies "Ready:" 0 block | sed -n 3p)" "	name: eph-1-ab"
check "a Queued line is a reply" "$(printf '%s' "$reply" | replies "Queued:" 0 line | cut -f 1)" 5
check "the answer after a command" "$(printf '%s' "$reply" | replies "Done:|Refused:" 8 line | cut -f 2)" "Done: /extend 2h."
check "no JSON is a fault, not an empty list" "$(printf 'oops' | replies "" 0 line 2>&1 || echo $?)" 3
check "no answer is a fault, not an empty list" "$(printf '' | replies "" 0 line 2>&1 || echo $?)" 3
check "an object is a fault, not a list" "$(printf '[]\n{"id": 1}' | replies "" 0 line 2>&1 || echo $?)" 3

# comments with stubs of curl and gh: page N is $t/pN; a file off-NAME
# makes the stub NAME fail.
python3 -I -c '
import json, sys
q = {"author_association": "MEMBER", "body": "Queued: position 1."}
json.dump([dict(q, id=i) for i in range(1, 101)], open(sys.argv[1] + "/p1", "w"))
json.dump([{"id": 101, "author_association": "MEMBER", "body": "Ready: eph-1-ab"}], open(sys.argv[1] + "/p2", "w"))
' "$t"
for c in curl gh; do
    # shellcheck disable=SC2016
    printf '#!/bin/sh\n[ ! -f "%s/off-%s" ] || exit 22\ncat "%s/p$(printf "%%s" "$*" | sed -n "s/.*[?&]page=\\([0-9]*\\).*/\\1/p")"\n' \
        "$t" "$c" "$t" > "$t/bin/$c"
done
chmod 755 "$t/bin/curl" "$t/bin/gh"
pages() { sh -c ". '$here/test-machine.sh'; PATH='$t/bin:$PATH' repo=O/r n=7; comments" 2> /dev/null; }
check "comments reads the reply on the second page" "$(pages | replies "Ready:" 0 line | cut -f 1)" 101
: > "$t/off-curl"
check "comments reads the pages with gh when the mirror fails" "$(pages | replies "" 0 line | wc -l)" 101
mv "$t/p2" "$t/p2.off"
check "a failed read of a page gives no comments" "$(pages | wc -c) $(pages > /dev/null || echo failed)" "0 failed"

issue "$reply"
# The usage and the errors name OWNER/NAME#N (PodUtils/podvm#723).
run wait_reply PodUtils/podcrates
check "wait with no #N names OWNER/NAME#N" "$code $(cat "$t/err")" "64 test-machine: wait: give OWNER/NAME#N"
run wait_reply PodUtils/podcrates#x
check "wait with no number names OWNER/NAME#N" "$code $(cat "$t/err")" "64 test-machine: wait: give OWNER/NAME#N, not PodUtils/podcrates#x"
check "the script names no OWNER/REPO" "$(grep -c 'OWNER/REPO' "$here/test-machine.sh")" 0
run wait_reply PodUtils/podcrates#7
check "wait: Ready is exit 0 with the block" "$code $(sed -n 3p "$t/out")" "0 name: eph-1-ab"
check "wait: the ignored fields go to stderr" "$(grep -c 'ignored: arch' "$t/err")" 1
issue "${reply%]}, {\"id\": 10, \"author_association\": \"MEMBER\", \"body\": \"Expiring: eph-1-ab at T (in 15 minutes).\"}]"
run wait_reply PodUtils/podcrates#7
check "wait: Expiring goes to stderr, the exit stays 0" "$code $(grep -c '^test-machine: Expiring: eph-1-ab' "$t/err")" "0 1"
issue "${reply%]}, {\"id\": 11, \"author_association\": \"MEMBER\", \"body\": \"Destroyed: eph-1-ab, expired.\"}]"
run wait_reply PodUtils/podcrates#7
check "wait: Destroyed is exit 1" "$code $(cat "$t/out")" "1 Destroyed: eph-1-ab, expired."
issue '[]'
run wait_reply PodUtils/podcrates#7 --timeout 0
check "wait: no reply in the limit is exit 2" "$code" 2
run wait_reply PodUtils/podcrates#7 --timeout
check "wait: --timeout with no value is a usage error" "$code $(cat "$t/err")" "64 test-machine: wait: --timeout needs a number of seconds"
run wait_reply PodUtils/podcrates#7 --timeout 5m
check "wait: a bad --timeout is a usage error" "$code" 64
run wait_reply
check "wait: no issue is a usage error" "$code" 64
# The first lines and the block keys of https://eph.ajam.dev/llms-full.txt.
issue '[{"id": 5, "author_association": "MEMBER", "body": "Not made: the host refused the create."}]'
run wait_reply PodUtils/podcrates#7
check "wait: Not made is exit 1" "$code $(cat "$t/out")" "1 Not made: the host refused the create."
issue "${reply%]}, {\"id\": 14, \"author_association\": \"MEMBER\", \"body\": \"Stopped: eph-1-ab stopped with its host.\"}]"
run wait_reply PodUtils/podcrates#7
check "wait: Stopped after Ready is exit 1" "$code $(cat "$t/out")" "1 Stopped: eph-1-ab stopped with its host."
issue "${reply%]}, {\"id\": 14, \"author_association\": \"MEMBER\", \"body\": \"Stopped: eph-1-ab.\"}, {\"id\": 15, \"author_association\": \"MEMBER\", \"body\": \"Restarted: eph-1-ab runs again.\"}]"
run wait_reply PodUtils/podcrates#7
check "wait: Restarted after Stopped is exit 0" "$code" 0
block='Ready: test machine eph-1-ab at 100.1.2.3 until T (m vm).\n\n```text\nname: eph-1-ab\nsize: m (cpus 2, memory 2.5G, disk 25G)\nsize-asked: xl\nsetup: full (failed: zig; log /var/log/eph-setup.log)\ngateway-key: '
end='\n```"}]'
issue "[{\"id\": 7, \"author_association\": \"MEMBER\", \"body\": \"${block}SHA256:other (*.eph.ajam.dev)\nignored: -$end"
run wait_reply PodUtils/podcrates#7
check "wait: a size that the fleet changed goes to stderr" "$code $(grep -c '^test-machine: the fleet changed the size; asked: xl$' "$t/err")" "0 1"
check "wait: a failed step of the setup goes to stderr" "$(grep -c '^test-machine: a step of the setup failed: full (failed: zig' "$t/err")" 1
check "wait: a gateway key that is not the pin goes to stderr" "$(grep -c "gateway key SHA256:other (\*.eph.ajam.dev), not $GATEWAY_KEY" "$t/err")" 1
check "wait: ignored - gives no note" "$(grep -c 'ignored' "$t/err")" 0
issue "[{\"id\": 7, \"author_association\": \"MEMBER\", \"body\": \"${block}$GATEWAY_KEY (*.eph.ajam.dev)$end"
run wait_reply PodUtils/podcrates#7
check "wait: the pinned gateway key gives no note" "$code $(grep -c 'gateway key' "$t/err")" "0 0"

issue "${reply%]}, {\"id\": 12, \"author_association\": \"MEMBER\", \"body\": \"Done: /key.\"}]"
run send PodUtils/podcrates#7 key "$(cat "$t/w.pub")"
check "send key takes the line as one argument" "$code $(cat "$t/gh")" "0 api repos/PodUtils/podcrates/issues/7/comments -f body=/key ssh-ed25519 BBBB w --jq .id"
rm "$t/gh"
run send PodUtils/podcrates#7 key ssh-ed25519 BBBB w
check "send key takes the words of the line" "$code $(cat "$t/gh")" "0 api repos/PodUtils/podcrates/issues/7/comments -f body=/key ssh-ed25519 BBBB w --jq .id"
check "send prints the Done answer" "$(cat "$t/out")" "Done: /key."
run send PodUtils/podcrates#7 key AAAA
check "send key refuses a line that is not a key" "$code" 64
run send PodUtils/podcrates#7 key "$(cat "$t/w.pub" "$t/w.pub")"
check "send key refuses two lines" "$code" 64
run send PodUtils/podcrates#7 release
check "send release names the close" "$code $(grep -c 'release PodUtils/podcrates#7' "$t/err")" "64 1"
issue "${reply%]}, {\"id\": 12, \"author_association\": \"MEMBER\", \"body\": \"Destroyed: eph-1-ab, expired.\"}]"
run send PodUtils/podcrates#7 status
check "send stops at a Destroyed line" "$code $(cat "$t/out")" "1 Destroyed: eph-1-ab, expired."
run send PodUtils/podcrates#7 bogus
check "send: an unknown command is a usage error" "$code" 64
run send PodUtils/podcrates#7 extend 2 hours
check "send: extend with two words is a usage error" "$code" 64
run send PodUtils/podcrates#7 extend 2x
check "send: extend with no m, h or d is a usage error" "$code" 64
issue "${reply%]}, {\"id\": 12, \"author_association\": \"MEMBER\", \"body\": \"Done: /extend 90m.\"}]"
run send PodUtils/podcrates#7 extend 90m
check "send extend 90m posts /extend 90m" "$code $(cat "$t/gh")" "0 api repos/PodUtils/podcrates/issues/7/comments -f body=/extend 90m --jq .id"

issue "$reply"
printf '%s' "${reply%]}, {\"id\": 13, \"author_association\": \"MEMBER\", \"body\": \"Destroyed: eph-1-ab, issue closed.\"}]" > "$t/after"
run release PodUtils/podcrates#7
check "release closes the issue" "$(cat "$t/gh")" "api -X PATCH repos/PodUtils/podcrates/issues/7 -f state=closed -f state_reason=completed"
check "release waits for its Destroyed line" "$code $(cat "$t/out")" "0 Destroyed: eph-1-ab, issue closed."
issue "${reply%]}, {\"id\": 11, \"author_association\": \"MEMBER\", \"body\": \"Destroyed: eph-1-ab, expired.\"}]"
run release PodUtils/podcrates#7
check "release of a machine that is gone closes the issue" "$code $(grep -c PATCH "$t/gh") $(cat "$t/out")" "0 1 Destroyed: eph-1-ab, expired."
issue "$reply"
printf '%s' "$reply" > "$t/after"
run release PodUtils/podcrates#7 --timeout 0
check "release: no Destroyed line in the limit is exit 2" "$code" 2
stopped="${reply%]}, {\"id\": 14, \"author_association\": \"MEMBER\", \"body\": \"Stopped: eph-1-ab.\"}"
issue "$stopped]"
printf '%s' "$stopped, {\"id\": 15, \"author_association\": \"MEMBER\", \"body\": \"Destroyed: eph-1-ab, issue closed.\"}]" > "$t/after"
run release PodUtils/podcrates#7
check "release of a stopped machine waits for its Destroyed line" "$code $(cat "$t/out")" "0 Destroyed: eph-1-ab, issue closed."
issue '[{"id": 5, "author_association": "MEMBER", "body": "Not made: the host refused the create."}]'
printf '[]' > "$t/after"
run release PodUtils/podcrates#7 --timeout 0
check "release after Not made closes the issue and does not wait" "$code $(grep -c PATCH "$t/gh") $(cat "$t/out")" "0 1 Not made: the host refused the create."

[ "$fail" = 0 ] && echo "test-machine self-test: passed"
exit "$fail"
