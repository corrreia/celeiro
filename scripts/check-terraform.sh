#!/usr/bin/env bash
# Checks deploy/terraform without any cloud account: formatting, then for
# every module and example `validate` and `terraform test`, which plans
# each against a mocked provider.
set -euo pipefail
cd "$(dirname "$0")/../deploy/terraform"
tf=${TERRAFORM:-terraform}
"$tf" fmt -recursive -check
fail=0
for d in modules/cloud-init modules/*/tests/.. */tests/..; do
  d=$(cd "$d" && pwd)
  name=${d#"$PWD"/}
  if (cd "$d" && "$tf" init -backend=false -input=false >/dev/null && "$tf" validate >/dev/null &&
    { [ ! -d tests ] || "$tf" test >/dev/null; }); then
    echo "ok    $name"
  else
    echo "FAIL  $name"
    fail=1
  fi
done
exit $fail
