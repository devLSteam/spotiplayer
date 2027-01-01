#!/usr/bin/env bash
# Copies this repository from GitHub to GitLab. Run by .github/workflows/mirror.yml
# and, for the other direction, import.yml.
#
#   tools/mirror.sh code            branches and tags
#   tools/mirror.sh gone branch x   a branch that was deleted here
#   tools/mirror.sh release v1.2.3  a release with its files
#   tools/mirror.sh import          releases that only GitLab has, to GitHub
#
# Needs GITLAB_TOKEN, except for the import, and for releases gh with GH_TOKEN,
# curl and jq.
set -Eeuo pipefail

[ "${1-}" = import ] || : "${GITLAB_TOKEN:?the secret GITLAB_TOKEN is missing}"
path=lsdevteam/spotiplayer
api=https://gitlab.com/api/v4/projects/${path/\//%2F}

# The token comes from a file, as arguments can be seen by other programs.
secrets=$(mktemp -d)
trap 'rm -rf "$secrets"' EXIT
printf 'header = "PRIVATE-TOKEN: %s"\n' "${GITLAB_TOKEN-}" >"$secrets/curl"
gitlab() { curl -sS --fail-with-body --retry 3 -K "$secrets/curl" "$@"; }

sign_in() {
    printf '#!/bin/sh\ncase "$1" in Username*) echo oauth2 ;; *) echo "$GITLAB_TOKEN" ;; esac\n' >"$secrets/ask"
    chmod +x "$secrets/ask"
    export GIT_ASKPASS=$secrets/ask GIT_TERMINAL_PROMPT=0
}

code() {
    sign_in
    git fetch -q --prune origin '+refs/heads/*:refs/remotes/origin/*' '+refs/tags/*:refs/tags/*'
    git symbolic-ref -q --delete refs/remotes/origin/HEAD || true
    # What is only at GitLab stays there.
    git push "https://gitlab.com/$path.git" '+refs/remotes/origin/*:refs/heads/*'
    git push "https://gitlab.com/$path.git" 'refs/tags/*:refs/tags/*'
}

gone() {
    # Tags stay, as releases need them.
    [ "$1" = branch ] || return 0
    [[ $2 != main ]] || { echo "main is never deleted" >&2; exit 1; }
    sign_in
    git push "https://gitlab.com/$path.git" --delete "refs/heads/$2"
}

release() {
    local tag=$1 version=${1#v} files info links='[]' name url body
    [[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "$tag is no release of the app"; return; }
    files=$(mktemp -d)
    info=$(gh release view "$tag" --json name,body,isDraft,targetCommitish)
    [ "$(jq .isDraft <<<"$info")" = false ] || { echo "$tag is a draft"; return; }
    gh release download "$tag" --dir "$files"
    for file in "$files"/*; do
        name=$(basename "$file")
        url=$api/packages/generic/spotiplayer/$version/$name
        # A file that is the same already is not sent again.
        if ! curl -fsSL "$url" 2>/dev/null | cmp -s - "$file"; then
            gitlab --upload-file "$file" "$url" >/dev/null
            curl -fsSL --retry 3 "$url" | cmp - "$file"
        fi
        echo "$name is there"
        links=$(jq -c --arg name "$name" --arg url "$url" \
            '. + [{name: $name, url: $url, link_type: "package"}]' <<<"$links")
    done
    # Last, so that the app never finds a release without files.
    body=$(jq -c --arg tag "$tag" --argjson links "$links" \
        '{tag_name: $tag, ref: .targetCommitish, name: .name, description: .body, assets: {links: $links}}' <<<"$info")
    if curl -fsS "$api/releases/$tag" >/dev/null 2>&1; then
        gitlab -X PUT --json "$(jq -c '{name, description}' <<<"$body")" "$api/releases/$tag" >/dev/null
    else
        gitlab --json "$body" "$api/releases" >/dev/null
    fi
    echo "released $tag"
}

import() {
    local all here tag version one files name url latest
    all=$(curl -fsSL --retry 3 "$api/releases?per_page=100")
    here=$(gh release list --limit 1000 --json tagName --jq '.[].tagName')
    latest=$(jq -r '.[].tag_name' <<<"$all" | sort -V | tail -n 1)
    # The oldest first, as the page sorts them by when they were made.
    for tag in $(jq -r '.[].tag_name' <<<"$all" | sort -V); do
        ! grep -qxF "$tag" <<<"$here" || continue
        version=${tag#v}
        one=$(jq --arg tag "$tag" '.[] | select(.tag_name == $tag)' <<<"$all")
        files=$(mktemp -d)
        while IFS=$'\t' read -r name url; do
            curl -fsSL --retry 3 -o "$files/$(basename "$name")" "$url"
        done < <(jq -r '.assets.links[] | [.name, .url] | @tsv' <<<"$one")
        jq -r .description <<<"$one" >"$secrets/notes"
        gh release create "$tag" "$files"/* --target "$(jq -r .commit.id <<<"$one")" \
            --title "spotiplayer $version" --notes-file "$secrets/notes" \
            --latest="$([ "$tag" = "$latest" ] && echo true || echo false)"
        rm -rf "$files"
    done
}

case "${1-}:$#" in
    code:1) code ;;
    gone:3) gone "$2" "$3" ;;
    release:2) release "$2" ;;
    import:1) import ;;
    *) echo "usage: mirror.sh code | gone <type> <name> | release <tag> | import" >&2; exit 1 ;;
esac
