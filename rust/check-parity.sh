#!/usr/bin/env bash
# check-parity.sh [OWNER]: fails unless every Qt test (or every one of OWNER's) names
# Rust tests that cargo would really run, or gives a reason. Entries look like
# scout-core:fileops::tests::renames_never_replace, comma separated, or "n/a: reason".
cd "$(dirname "$0")" || exit 1
run=/vault/userdata/cache/scout-rune/run
[ -x "$run" ] && cargo=("$run" mbx) || cargo=(cargo)
status=0 rows=0
problem() { echo "$*"; status=1; }
declare -A lists
runs() { # CRATE TEST
    if [ -z "${lists[$1]+x}" ]; then
        lists[$1]=$(comm -23 <("${cargo[@]}" test -q -p "$1" -- --list 2> /dev/null | grep ': test$' | sort) \
            <("${cargo[@]}" test -q -p "$1" -- --list --ignored 2> /dev/null | grep ': test$' | sort))
    fi
    grep -qxF "$2: test" <<< "${lists[$1]}"
}
diff <(sed -n '/private slots:/,$p' ../tests/test_scout.cpp | grep -oP '^    void \K\w+(?=\(\) \{)' | grep -vE '^(init|cleanup)TestCase$' | sort) \
    <(grep -v '^#' parity.tsv | cut -f1 | sort) || problem "parity.tsv and tests/test_scout.cpp list different tests"
while IFS=$'\t' read -r qt owner tests || [ -n "$qt" ]; do
    [[ $qt == \#* || ( -n ${1:-} && $owner != "$1" ) ]] && continue
    rows=$((rows + 1))
    if [[ $tests == n/a:* ]]; then
        [[ ${tests#n/a:} =~ [a-z]{3} ]] || problem "$qt: n/a needs a reason"
        continue
    fi
    read -ra names <<< "${tests//,/ }"
    [ ${#names[@]} -gt 0 ] || problem "unported: $qt ($owner)"
    for t in "${names[@]}"; do
        [[ $t == *:* ]] && runs "${t%%:*}" "${t#*:}" || problem "$qt: no such test: $t"
    done
done < parity.tsv
[ "$rows" -gt 0 ] || problem "no rows for ${1:-anyone}"
exit $status
