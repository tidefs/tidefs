#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Exercise Git's actual hook against disposable repositories.
set -eu
hook=$(cd "$(dirname "$0")/../.." && pwd)/.githooks/pre-push
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null LC_ALL=C
export GIT_AUTHOR_NAME='Pavel Snajdr' GIT_AUTHOR_EMAIL='snajpa@snajpa.net'
export GIT_COMMITTER_NAME="$GIT_AUTHOR_NAME" GIT_COMMITTER_EMAIL="$GIT_AUTHOR_EMAIL"
git init --bare --initial-branch=master -q "$scratch/remote.git"
git init --initial-branch=master -q "$scratch/local"
cd "$scratch/local"
git remote add origin "$scratch/remote.git"
git commit -qm 'Existing base' --allow-empty
git push -q origin master
base=$(git rev-parse HEAD)
git config --local core.hooksPath "$(dirname "$hook")"
remote_tip() { git --git-dir="$scratch/remote.git" rev-parse --verify "$1"; }
refuse() {
    reason=$1; shift
    if git push "$@" >"$scratch/refusal.log" 2>&1; then
        echo "Unexpected successful push: $*" >&2; exit 1
    fi
    grep -F 'TideFS push refused:' "$scratch/refusal.log"
    grep -Fq "$reason" "$scratch/refusal.log"
}
GIT_AUTHOR_NAME='TideFS Session 4' GIT_AUTHOR_EMAIL='tidefs-session4@users.noreply.github.com' \
    git commit -qm 'Bad ancestor author' --allow-empty
bad=$(git rev-parse HEAD)
printf '%s\n' 'Pavel Snajdr <snajpa@snajpa.net> TideFS Session 4 <tidefs-session4@users.noreply.github.com>' > .mailmap
git add .mailmap
git commit -qm 'Good tip and misleading mailmap'
refuse 'unapproved author' origin master
test "$(remote_tip refs/heads/master)" = "$base"
refuse 'unapproved author' origin HEAD:refs/heads/bad-branch
test -z "$(git ls-remote --heads origin refs/heads/bad-branch)"
git tag -a -m test bad-tag HEAD
refuse 'unapproved author' origin refs/tags/bad-tag
test -z "$(git ls-remote --tags origin refs/tags/bad-tag)"
git replace "$bad" "$base"
refuse 'unapproved author' --force origin master
git replace -d "$bad" >/dev/null

git switch -qc verified "$base"
GIT_COMMITTER_NAME='Session 10' git commit -qm 'Bad committer with approved email' --allow-empty
refuse 'unapproved committer' origin HEAD:master
test "$(remote_tip refs/heads/master)" = "$base"
git switch -qc clean "$base"
git commit -qm 'Valid author and committer' --allow-empty
good=$(git rev-parse HEAD)
git push -q origin HEAD:master HEAD:refs/heads/clean
test "$(remote_tip refs/heads/master)" = "$good"
test "$(remote_tip refs/heads/clean)" = "$good"
refuse 'master requires a fast-forward' --force origin "$base:refs/heads/master"
test "$(remote_tip refs/heads/master)" = "$good"

# A missing, concurrently advanced destination base must not yield an empty pass.
git clone -q "$scratch/remote.git" "$scratch/other"
git -C "$scratch/other" commit -qm 'Remote advanced' --allow-empty
git -C "$scratch/other" push -q origin master
foreign=$(remote_tip refs/heads/master)
git commit -qm 'Locally approved but stale' --allow-empty
refuse 'rev-parse' --force origin HEAD:master
test "$(remote_tip refs/heads/master)" = "$foreign"

# A bare publishing relay has no worktree-relative hook path.
git clone --bare -q "$scratch/remote.git" "$scratch/relay.git"
install -m 755 "$hook" "$scratch/relay.git/hooks/pre-push"
git -C "$scratch/relay.git" fetch -q "$scratch/local" master:refs/heads/refused
if git -C "$scratch/relay.git" push "$scratch/remote.git" refused:refs/heads/refused \
    >"$scratch/bare-refusal.log" 2>&1; then
    echo 'Bare relay accepted an unapproved author' >&2; exit 1
fi
grep -F 'has unapproved author' "$scratch/bare-refusal.log"
test -z "$(git ls-remote --heads origin refs/heads/refused)"
git -C "$scratch/relay.git" push -q "$scratch/remote.git" HEAD:refs/heads/accepted
test "$(remote_tip refs/heads/accepted)" = "$foreign"
printf '%s\n' 'PUSH-GUARD-PASS'
