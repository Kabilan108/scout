#!/usr/bin/env bash
# check-parity.sh [OWNER]: fails unless every Qt test (or every one of OWNER's) names Rust tests that exist, or a reason.
cd "$(dirname "$0")" || exit 1
status=0
sed -n '/private slots:/,$p' ../tests/test_scout.cpp | grep -oP '^    void \K\w+(?=\(\) \{)' | grep -vE '^(init|cleanup)TestCase$' |
    sort | diff - <(grep -v '^#' parity.tsv | cut -f1 | sort) || { echo "parity.tsv and tests/test_scout.cpp list different tests"; status=1; }
while IFS=$'\t' read -r qt owner tests; do
    [[ $qt == \#* || ( -n ${1:-} && $owner != "$1" ) ]] && continue
    [ -n "$tests" ] || { echo "unported: $qt ($owner)"; status=1; continue; }
    [[ $tests == n/a:* ]] && continue
    for t in ${tests//,/ }; do
        grep -rqE "fn ${t##*::}\(" crates --include='*.rs' || { echo "$qt: no test named $t"; status=1; }
    done
done < parity.tsv
exit $status
