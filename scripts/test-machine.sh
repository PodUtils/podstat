#!/bin/sh
# Ask the operator's fleet for a throwaway test machine, and reach it
# (docs/session-protocol.md, item 7). The fleet's side: https://eph.ajam.dev/llms.txt
#
#   sh scripts/test-machine.sh setup
#   sh scripts/test-machine.sh request [--size s|m|l|xl|6v12g40d] [--kind container|vm]
#       [--docker auto|yes|no] [--ttl 2h] [--kvm required|not-required]
#       [--setup vanilla|basic|full] [--user root|user] [--disk 40G]
#       [--repo OWNER/NAME@REF] [--key FILE.pub]... [--field NAME=VALUE]...
#       [--open OWNER/NAME] PURPOSE...
#   sh scripts/test-machine.sh wait OWNER/NAME#N [--timeout SECONDS]
#   sh scripts/test-machine.sh send OWNER/NAME#N COMMAND [ARGUMENT...]
#   sh scripts/test-machine.sh release OWNER/NAME#N [--timeout SECONDS]
#   sh scripts/test-machine.sh ssh [--user] NAME [COMMAND...]
#   sh scripts/test-machine.sh --self-test   (scripts/test-machine-test.sh)
#
# setup installs podssh (pinned by SHA-256) as the WebSocket lane of eph-ssh
# (through HTTPS_PROXY), the OpenSSH client and rsync, a key, the host key of
# the gateway (checked against its pinned fingerprint), and a block
# "Host *.<domain>" in $HOME/.ssh/config. It skips each step that is done.
# request prints the issue of spec 2, with the key of setup and each --key;
# --field adds a field that the script does not know; --open files it (gh).
# wait reads the comments of the issue until the reply of the team: it
# prints the first line and the block; exit 0 on "Ready:" or "Restarted:",
# 1 on "Not accepted:", "Not made:", "Stopped:" or "Destroyed:", 2 at the
# limit (900 s). "Queued:", "Expiring:" and the notes of the block go to stderr.
# send posts a command of the fleet (extend 2h, status, key LINE, reboot,
# restart, reset, retry): exit 0 on "Done:", 1 on "Refused:" or on a
# "Destroyed:" line after the command, 2 at the limit (600 s).
# release closes the issue (a close is the release) and waits for its
# "Destroyed:" line: exit 0, 2 at the limit (900 s).
# ssh runs `ssh -F $HOME/.ssh/config`; --user logs in as uid 1000.
# Exit 64: a usage error. EPH_SSH_URL names another gateway (default
# https://eph.ajam.dev); EPH_GATEWAY_KEY another fingerprint of its key.
set -eu

PODSSH_VERSION=${PODSSH_VERSION:-v1.1.0-beta.3}
ORIGIN=${EPH_SSH_URL:-https://eph.ajam.dev}
ORIGIN=${ORIGIN%/}
DOMAIN=${ORIGIN#*://}
DOMAIN=${DOMAIN%%/*}
tools=${PODCRATES_TOOLS:-$HOME/.local/podcrates}
# The fingerprint of the host key of the gateway (#279: a new key comes as
# a second line of known_hosts 7 days before the old one goes).
GATEWAY_KEY=${EPH_GATEWAY_KEY:-SHA256:YkTj5waCvest8fUX2b+WWBwEc8NlQz3hoDbMNfpmIgQ}
nl='
'

say() { printf 'test-machine: %s\n' "$*" >&2; }
die() { say "$*" && exit 1; }
# A usage error: exit 64, as sysexits.h. Exit 2 means a timeout.
bad() { say "$*" && exit 64; }
usage() { awk 'NR > 1 && !/^#/ { exit } NR > 1' "$0" | sed 's/^# \{0,1\}//'; }

# The machine of a host name: its first label. A name is eph-, then 1 to
# 40 of a-z, 0-9 and -, as the gateway takes it.
machine_of() {
    m=${1%%.*}
    case $m in eph-*) ;; *) m=eph-$m ;; esac
    rest=${m#eph-}
    case $rest in '' | *[!a-z0-9-]*) return 1 ;; esac
    [ "${#rest}" -le 40 ] || return 1
    printf '%s\n' "$m"
}

# The ssh_config block, first in the file so that no earlier "Host *"
# wins; "Match all" gives the lines after it back to each host. The
# markers are those of the gateway's own setup.sh: each replaces the other.
# OpenSSH reads the home of passwd, not $HOME: the paths are absolute, and
# ssh_to gives the file with -F.
write_config() {
    key=$1 lane=$2 conf=$HOME/.ssh/config
    touch "$conf"
    tmp=$conf.test-machine.$$
    {
        printf '%s\n' '# BEGIN eph-ssh (podcrates scripts/test-machine.sh)' "Host *.$DOMAIN" \
            "  ProxyCommand \"$lane\" %h" '  User root' "  IdentityFile \"$key\"" '  IdentitiesOnly yes' \
            "  UserKnownHostsFile \"$HOME/.ssh/known_hosts\"" '  StrictHostKeyChecking yes' \
            '  ServerAliveInterval 30' '  ConnectTimeout 30' 'Match all' '# END eph-ssh'
        awk '/^# BEGIN eph-ssh/{skip=1} !skip{print} /^# END eph-ssh/{skip=0}' "$conf"
    } > "$tmp"
    chmod 600 "$tmp"
    mv "$tmp" "$conf"
}

# The ProxyCommand: podssh carries the bytes of ssh in a WebSocket to the
# gateway (/ws/NAME), through HTTPS_PROXY when it is set. The text of the
# program takes no expansion here.
# shellcheck disable=SC2016
write_lane() {
    lane=$1 podssh=$2 tmp=$1.$$
    printf '#!/bin/sh\n# The ProxyCommand of ssh for *.%s (scripts/test-machine.sh of podcrates).\nm=${1%%%%.*}\nexec "%s" pipe - "wss://%s/ws/$m"\n' \
        "$DOMAIN" "$podssh" "$DOMAIN" > "$tmp"
    chmod 755 "$tmp"
    mv "$tmp" "$lane"
}

# The answer of the gateway's known_hosts: one line or more, each
# "HOSTS TYPE KEY", HOSTS a list with commas of *.DOMAIN and DOMAIN alone
# (the gateway gives "*.DOMAIN,DOMAIN ssh-ed25519 ..."), and *.DOMAIN in
# the list of each line.
known_ok() {
    [ -n "$1" ] || return 1
    printf '%s\n' "$1" | awk -v d="$DOMAIN" '
        NF < 3 || $2 !~ /^(ssh-|ecdsa-)/ { bad = 1; next }
        {
            n = split($1, h, ",")
            wild = 0
            for (i = 1; i <= n; i++) {
                if (h[i] == "*." d) wild = 1
                else if (h[i] != d) bad = 1
            }
            if (!wild) bad = 1
        }
        END { exit bad }'
}

# The first key of ~/.ssh, as ssh tries them.
key_file() {
    for k in id_ed25519 id_ecdsa id_rsa; do
        [ ! -f "$HOME/.ssh/$k" ] || { printf '%s\n' "$HOME/.ssh/$k" && return 0; }
    done
    return 1
}

install_podssh() {
    case "$(uname -s)-$(uname -m)" in
        Linux-x86_64) name=x86_64-unknown-linux-musl sum=3026e100ebcb5dc955e7fda7726506869fac0561b8e2ac26ef062f964effab33 ;;
        Linux-aarch64 | Linux-arm64) name=aarch64-unknown-linux-musl sum=9ece98a53cc233fba7d46a12ec0e0518b19dca75d0e1340d1908843d9f055fdc ;;
        Darwin-arm64) name=aarch64-apple-darwin sum=4f1f62c710cf0da34bcba27c74a5c4b03f6ab9d57012cc0c9bd3e1d2c28820ee ;;
        Darwin-x86_64) name=x86_64-apple-darwin sum=fb3d51eb1ce1577bad6bdc1979ebd9821d1cddec0dadd2fee6605952ce44439c ;;
        *) die "no pinned podssh for $(uname -s) $(uname -m)" ;;
    esac
    [ "$PODSSH_VERSION" = v1.1.0-beta.3 ] || die "the pins are for podssh v1.1.0-beta.3, not $PODSSH_VERSION"
    name=podssh-$name dir=$tools/podssh-$PODSSH_VERSION
    bin=$dir/$name
    mkdir -p "$dir"
    # A second setup checks the file again and downloads nothing.
    if ! sum_ok "$sum" "$bin"; then
        url=https://github.com/PodUtils/podssh/releases/download/$PODSSH_VERSION/$name
        i=0
        until curl -qfsSL --max-time 300 -o "$bin.part" "$url"; do
            i=$((i + 1))
            [ "$i" -lt 4 ] || die "could not download $url"
            sleep $((i * 5))
        done
        sum_ok "$sum" "$bin.part" || {
            rm -f "$bin.part"
            die "$name has another SHA-256 than $sum"
        }
        chmod 755 "$bin.part"
        mv "$bin.part" "$bin"
    fi
    printf '%s\n' "$bin"
}

have() { command -v "$1" > /dev/null 2>&1; }
sum_ok() {
    [ -f "$2" ] || return 1
    sha=sha256sum
    have sha256sum || sha="shasum -a 256"
    # shellcheck disable=SC2086
    echo "$1  $2" | $sha -c - > /dev/null 2>&1
}

# The OpenSSH client and rsync (for `rsync -e ssh`), with apt-get or apk
# as root or with sudo that asks for no password.
install_tools() {
    apt='' apk=''
    if ! have ssh || ! have ssh-keygen; then apt=openssh-client apk="openssh-client openssh-keygen"; fi
    have rsync || apt="$apt rsync" apk="$apk rsync"
    [ -n "$apt" ] || return 0
    sudo=none
    [ "$(id -u)" != 0 ] || sudo=
    ! have sudo || ! sudo -n -E true 2> /dev/null || sudo="sudo -n -E"
    # $sudo, $apt and $apk are lists of words: not quoted on purpose.
    # shellcheck disable=SC2086
    if have apt-get && [ "$sudo" != none ]; then
        export DEBIAN_FRONTEND=noninteractive
        $sudo apt-get install -y -qq --no-install-recommends $apt < /dev/null > /dev/null 2>&1 || {
            $sudo apt-get update -qq < /dev/null > /dev/null 2>&1 || true
            $sudo apt-get install -y -qq --no-install-recommends $apt < /dev/null > /dev/null
        }
    elif have apk && [ "$sudo" != none ]; then
        $sudo apk add -q $apk
    fi
    { have ssh && have ssh-keygen; } ||
        die "install the OpenSSH client (ssh and ssh-keygen) by hand: no apt-get or apk, or no root and no sudo with no password"
    have rsync || say "no rsync: install it by hand for rsync -e ssh"
}

setup() {
    case $HOME in /*) ;; *) die "HOME must be an absolute path, not '$HOME'" ;; esac
    umask 077
    mkdir -p "$HOME/.ssh" "$HOME/.local/bin" "$tools"
    podssh=$(install_podssh)
    say "podssh $PODSSH_VERSION: $podssh"
    install_tools
    known=$(curl -qfsS --max-time 30 "$ORIGIN/known_hosts") || die "could not read $ORIGIN/known_hosts"
    known_ok "$known" || die "unexpected answer from $ORIGIN/known_hosts: each line must be 'HOSTS TYPE KEY', the hosts *.$DOMAIN or $DOMAIN"
    fps=$(printf '%s\n' "$known" | ssh-keygen -lf - 2> /dev/null | awk '{print $2}')
    printf '%s\n' "$fps" | grep -qxF "$GATEWAY_KEY" ||
        die "no key of $ORIGIN/known_hosts has the fingerprint $GATEWAY_KEY (got: $(printf "%s " "$fps")); read #279 of podcrates, then set EPH_GATEWAY_KEY"
    touch "$HOME/.ssh/known_hosts"
    printf '%s\n' "$known" | while IFS= read -r line; do
        grep -qxF "$line" "$HOME/.ssh/known_hosts" || printf '%s\n' "$line" >> "$HOME/.ssh/known_hosts"
    done
    if ! key=$(key_file); then
        key=$HOME/.ssh/id_ed25519
        ssh-keygen -q -t ed25519 -N '' -C "test-machine@$(hostname 2> /dev/null || echo session)" -f "$key"
        say "made $key"
    fi
    lane=$HOME/.local/bin/eph-lane
    write_lane "$lane" "$podssh"
    write_config "$key" "$lane"
    say "ready: sh $0 ssh NAME (ssh -F $HOME/.ssh/config root@NAME.$DOMAIN)"
    say "key: $(ssh-keygen -lf "$key.pub")"
}

request() {
    fields='' repo='' keys=''
    add() { fields="$fields$1$nl"; }
    # The field $1 when $v matches the ERE $2 (the forms of llms.txt).
    form() { printf '%s\n' "$v" | grep -Eq "^($2)\$" || bad "request: --$1 is $3" && add "$1: $v"; }
    while [ "$#" -gt 0 ]; do
        case $1 in
            --) shift && break ;;
            -?*) [ -n "${2:-}" ] || bad "request: $1 needs a value" ;;
            *) break ;;
        esac
        v=$2
        # A new line in a value would add a field.
        case $v in *"$nl"*) bad "request: the value of $1 is one line" ;; esac
        case $1 in
            # A preset, or an exact spec: CPUs, memory (g or m), [01]k for KVM, disk.
            --size) form size 's|m|l|xl|([a-z]+-)*[1-9][0-9]*v[1-9][0-9]*[gm]([01]k)?([1-9][0-9]*d)?' "s, m, l, xl or an exact spec, as 6v12g40d" ;;
            --kind) form kind 'container|vm' "container or vm" ;;
            --docker) form docker 'auto|yes|no' "auto, yes or no" ;;
            --kvm) form kvm 'required|not-required' "required or not-required" ;;
            --setup) form setup 'vanilla|basic|full' "vanilla, basic or full" ;;
            --user) form user 'root|user' "root or user" ;;
            --ttl) form ttl '[1-9][0-9]*[mhd]' "a number and m, h or d, as 2h" ;;
            --disk) form disk '[1-9][0-9]*G' "a number of GiB, as 40G" ;;
            --repo) form repo '[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+(@[^ ]+)?' "OWNER/NAME or OWNER/NAME@REF" ;;
            --key)
                [ -f "$v" ] || bad "request: no file $v"
                keys="$keys$(head -n 1 "$v")$nl"
                ;;
            --field)
                case $v in [a-z]*=*) ;; *) bad "request: --field is NAME=VALUE" ;; esac
                add "${v%%=*}: ${v#*=}"
                ;;
            --open) repo=$v ;;
            *) bad "request: unknown flag $1" ;;
        esac
        shift 2
    done
    purpose=$*
    [ -n "$purpose" ] || bad "request: give the purpose: one line, what you will build or test"
    case $purpose in *"$nl"*) bad "request: the purpose is one line" ;; esac
    add "purpose: $purpose"
    case $fields in *"${nl}setup: "* | "setup: "*) ;; *) say "no --setup: vanilla is a bare Debian 13 (no git, no Rust); ask for basic or full to build" ;; esac
    if key=$(key_file) && [ -f "$key.pub" ]; then
        keys="$(cat "$key.pub")$nl$keys"
    elif [ -z "$keys" ]; then
        say "no key: run setup first, or the first login waits for the operator"
    fi
    while IFS= read -r k; do
        [ -z "$k" ] || add "pubkey: $k"
    done << EOF
$keys
EOF
    title="[test machine] requested: $purpose"
    # The body of spec 2: the title line, then one "name: value" line for
    # each field, in the order given.
    body=$(printf '[test machine] requested\nspec: 2\n%s' "$fields")
    if [ -z "$repo" ]; then
        printf '%s\n\n%s\n' "$title" "$body"
        return 0
    fi
    have gh || die "request --open needs gh; file the title and the body above with the tools of the harness"
    gh api "repos/$repo/issues" -f title="$title" -f body="$body" --jq '"\(.number) \(.html_url)"'
}

# The comments of the issue: each page of 100 (the mirror first, gh second)
# until a page has fewer, as JSON lists one after the other. Nothing when a
# read fails: a reply can be on the page that is missing.
comments() {
    page=1 all=
    while got=$(curl -qfsS --max-time 30 "https://forge.web.pkgforge.dev/github/repos/$repo/issues/$n/comments?per_page=100&page=$page&n=$$$(date +%s)" 2> /dev/null ||
        gh api "repos/$repo/issues/$n/comments?per_page=100&page=$page" 2> /dev/null); do
        all=$all$got$nl
        # A page that is not a list of 100 is the last; replies checks it.
        printf '%s' "$got" | python3 -I -c 'import json, sys; sys.exit(len(json.load(sys.stdin)) != 100)' 2> /dev/null &&
            [ "$page" -lt 50 ] && page=$((page + 1)) && continue
        printf '%s' "$all"
        return 0
    done
    return 1
}

# The replies of the team that start with one of the words of $1 (separated
# by |), after the comment id $2: for each, "ID<TAB>FIRST LINE", and with
# $3 = block the lines of its first fenced block, each after a tab.
replies() {
    python3 -I -c '
import json, sys
team = {"OWNER", "MEMBER", "COLLABORATOR"}
words = tuple(sys.argv[1].split("|"))
after = int(sys.argv[2])
text, at, data = sys.stdin.read(), 0, []
try:
    while at == 0 or text[at:].strip():  # the pages, one after the other
        page, at = json.JSONDecoder().raw_decode(text, len(text) - len(text[at:].lstrip()))
        if not isinstance(page, list):
            sys.exit(3)
        data += page
except ValueError:
    sys.exit(3)
for c in data:
    body = (c.get("body") or "").strip()
    lines = body.splitlines()
    if c.get("author_association") not in team or not lines or c["id"] <= after:
        continue
    if not lines[0].startswith(words):
        continue
    print("%d\t%s" % (c["id"], lines[0]))
    if sys.argv[3] == "block" and "```" in body:
        block = body.split("```")[1].split("\n", 1)[-1]
        for line in block.strip().splitlines():
            print("\t" + line)
' "$1" "$2" "$3"
}

# The first lines of $out ("ID<TAB>LINE"), and the reply $1 with its block.
heads() { printf '%s\n' "$out" | grep -v '^	' | grep . || true; }
show() { printf '%s\n' "$out" | awk -v id="$1" -F '\t' '$1 != "" { on = ($1 == id) } on { print $2 }'; }

# OWNER/NAME#N, then [--timeout SECONDS]: sets repo, n and limit.
target() {
    cmd=$1 limit=$2
    shift 2
    case ${1:-} in ?*/?*#*) ;; *) bad "$cmd: give OWNER/NAME#N" ;; esac
    repo=${1%#*} n=${1##*#}
    case $n in '' | *[!0-9]*) bad "$cmd: give OWNER/NAME#N, not $1" ;; esac
    shift
    case $#-${1:-} in
        0-) ;;
        2---timeout) limit=$2 ;;
        1---timeout) bad "$cmd: --timeout needs a number of seconds" ;;
        *) bad "$cmd: unknown arguments: $*" ;;
    esac
    case $limit in '' | *[!0-9]*) bad "$cmd: --timeout is a number of seconds, not '$limit'" ;; esac
}

# Read the replies of the team that start with a word of $1, after the
# comment $2, each 20 s, until the function $3 (which reads $out) returns
# 0 or 1, or the limit: then exit 2.
poll() {
    end=$(($(date +%s) + limit))
    while :; do
        out=$(comments | replies "$1" "$2" block) || out=
        rc=0
        "$3" || rc=$?
        [ "$rc" = 3 ] || return "$rc"
        [ "$(date +%s)" -lt "$end" ] || { say "no answer of the team on $repo#$n in $limit s" && return 2; }
        sleep 20
    done
}

# The notes of the block of the reply $1, on stderr: the fields that the
# fleet ignored, a size that it changed, a step of the setup that failed,
# and a gateway key that is not the pin.
notes() {
    show "$1" | awk -v pin="$GATEWAY_KEY" '{ k = $1; v = substr($0, length(k) + 2) }
        k == "ignored:" && v != "-" { print "the fleet ignored: " v }
        k == "size-asked:" { print "the fleet changed the size; asked: " v }
        k == "setup:" && v ~ /failed/ { print "a step of the setup failed: " v }
        k == "gateway-key:" && index(v, pin) != 1 { print "the reply gives the gateway key " v ", not " pin ": read #279 of podcrates" }' |
        sed 's/^/test-machine: /' >&2
}

# The last reply that gives the state of the machine; a "Queued:" or an
# "Expiring:" line after it goes to stderr.
on_wait() {
    head=$(heads | grep -v '	Expiring:' | tail -n 1)
    id=${head%%	*} last=${head#*	}
    exp=$(heads | awk -F '\t' -v id="${id:-0}" '$1 > id + 0 && $2 ~ /^Expiring:/ { l = $2 } END { print l }')
    case $last in
        Ready:* | Restarted:*)
            show "$id" && notes "$id"
            [ -z "$exp" ] || say "$exp"
            name=$(printf '%s\n' "$last" | grep -o 'eph-[a-z0-9-]*' | head -n 1)
            [ -z "$name" ] || say "connect: sh $0 ssh $name"
            return 0
            ;;
        # "Not made:" and "Stopped:" wait for /retry or /reset (send).
        "Not accepted:"* | "Not made:"* | Stopped:* | Destroyed:*) printf '%s\n' "$last" && return 1 ;;
        Queued:*) [ "$last" = "$queued" ] || say "$last"; queued=$last ;;
    esac
    return 3
}

wait_reply() {
    target wait 900 "$@"
    queued=
    poll "Ready:|Restarted:|Not accepted:|Not made:|Stopped:|Destroyed:|Queued:|Expiring:" 0 on_wait
}

# The first answer after the command: "Done:" with its block, "Refused:",
# or "Destroyed:" (the machine is gone: no answer comes).
on_answer() {
    head=$(heads | head -n 1)
    case ${head#*	} in
        Done:*) show "${head%%	*}" && return 0 ;;
        Refused:* | Destroyed:*) printf '%s\n' "${head#*	}" && return 1 ;;
    esac
    return 3
}

# Post a command of the fleet as the first line of a comment, then wait
# for its answer.
send() {
    [ "$#" -ge 2 ] || bad "send: give OWNER/NAME#N and a command: extend, status, key, reboot, restart, reset or retry"
    ref=$1 word=$2
    shift 2
    case $word in
        # The GitHub filter of the harness rewrites a comment "/release".
        release) bad "send: the release is a close of the issue: sh $0 release $ref" ;;
        status | reboot | restart | reset | retry) [ "$#" = 0 ] || bad "send: $word takes no argument" ;;
        extend) { [ "$#" = 1 ] && printf '%s\n' "$1" | grep -Eq '^[1-9][0-9]*[mhd]$'; } || bad "send: extend takes one duration, a number and m, h or d, as 2h" ;;
        key)
            # One argument "$(cat KEY.pub)" or the words of the line.
            case $* in
                *"$nl"*) bad "send: key takes one line, not a file of keys" ;;
                ssh-?*" "?* | ecdsa-?*" "?* | sk-?*" "?*) ;;
                *) bad "send: key takes one OpenSSH public key line (ssh-, ecdsa- or sk-): send $ref key \"\$(cat KEY.pub)\"" ;;
            esac
            ;;
        *) bad "send: unknown command $word" ;;
    esac
    target send 600 "$ref"
    have gh || die "send needs gh"
    line=/$word
    [ "$#" = 0 ] || line="$line $*"
    id=$(gh api "repos/$repo/issues/$n/comments" -f body="$line" --jq .id) || die "send: could not post $line"
    poll "Done:|Refused:|Destroyed:" "$id" on_answer
}

on_gone() {
    head=$(heads | grep '	Destroyed:' | head -n 1)
    [ -n "$head" ] || return 3
    printf '%s\n' "${head#*	}"
}

# The release is a close of the issue: the fleet deletes the machine and
# answers "Destroyed: NAME, issue closed.".
release() {
    target release 900 "$@"
    have gh || die "release needs gh"
    out=$(comments | replies "" 0 line) || die "release: could not read the comments of $repo#$n"
    after=$(heads | tail -n 1 | cut -f 1)
    state=$(heads | grep -E '	(Ready|Restarted|Stopped|Not accepted|Not made|Destroyed):' | tail -n 1 | cut -f 2-)
    gh api -X PATCH "repos/$repo/issues/$n" -f state=closed -f state_reason=completed > /dev/null ||
        die "release: could not close $repo#$n"
    case $state in
        # A stopped machine is still there: the close deletes it.
        Ready:* | Restarted:* | Stopped:*) ;;
        "") say "closed $repo#$n: no machine was ready" && return 0 ;;
        *) printf '%s\n' "$state" && return 0 ;;
    esac
    say "closed $repo#$n; waiting for its Destroyed: line"
    poll "Destroyed:" "${after:-0}" on_gone
}

ssh_to() {
    login=root
    if [ "${1:-}" = --user ]; then
        login=user
        shift
    fi
    [ "$#" -ge 1 ] || bad "ssh: give the machine NAME"
    m=$(machine_of "$1") || bad "ssh: not a name of a machine: $1"
    shift
    exec ssh -F "$HOME/.ssh/config" "$login@$m.$DOMAIN" "$@"
}

# scripts/test-machine-test.sh reads the functions with TEST_MACHINE_LIB=1.
[ -z "${TEST_MACHINE_LIB:-}" ] || return 0
case ${1:-} in
    setup) setup ;;
    request) shift && request "$@" ;;
    wait) shift && wait_reply "$@" ;;
    send) shift && send "$@" ;;
    release) shift && release "$@" ;;
    ssh) shift && ssh_to "$@" ;;
    --self-test) exec sh "$(dirname "$0")/test-machine-test.sh" ;;
    -h | --help) usage ;;
    *) usage >&2 && exit 64 ;;
esac
