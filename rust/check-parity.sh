#!/usr/bin/env bash
# check-parity.sh: fails unless every Qt test names Rust tests that cargo would really
# run, or gives a reason. CARGO_COMMAND can name another cargo. Entries look like
# scout-core:fileops::tests::renames_never_replace, comma separated, or "n/a: reason".
cd "$(dirname "$0")" || exit 1
read -ra cargo <<< "${CARGO_COMMAND:-cargo}"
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
while IFS=$'\t' read -r qt tests || [ -n "$qt" ]; do
    [[ $qt == \#* ]] && continue
    rows=$((rows + 1))
    if [[ $tests == n/a:* ]]; then
        [[ ${tests#n/a:} =~ [a-z]{3} ]] || problem "$qt: n/a needs a reason"
        continue
    fi
    read -ra names <<< "${tests//,/ }"
    [ ${#names[@]} -gt 0 ] || problem "unported: $qt"
    for t in "${names[@]}"; do
        [[ $t == *:* ]] && runs "${t%%:*}" "${t#*:}" || problem "$qt: no such test: $t"
    done
done < parity.tsv
[ "$rows" -gt 0 ] || problem "parity.tsv has no rows"
exit $status
