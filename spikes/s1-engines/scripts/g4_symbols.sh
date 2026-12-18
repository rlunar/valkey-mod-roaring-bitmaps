#!/usr/bin/env bash
# G4: only the module entry points are exported. No roaring_* (CRoaring) or
# other C symbols may be visible to the server or to other modules.
# Usage: scripts/g4_symbols.sh module.so [module.so ...]
set -euo pipefail
allowed='^(RedisModule_OnLoad|RedisModule_OnUnload|ValkeyModule_OnLoad|ValkeyModule_OnUnload)$'
rc=0
for so in "$@"; do
  defined=$(nm -D --defined-only "$so" | awk '{print $3}')
  extra=$(grep -Ev "$allowed" <<<"$defined" || true)
  roaring=$(nm -D "$so" | grep -c roaring || true)
  if [ -n "$extra" ] || [ "$roaring" != 0 ]; then
    echo "FAIL $so: extra exports: ${extra:-none}; roaring dynamic symbols: $roaring"; rc=1
  else
    echo "OK   $so: exports $(tr '\n' ' ' <<<"$defined")"
  fi
done
exit $rc
