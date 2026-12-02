#!/bin/sh
# Fails when a line of the fragment is not in the final kernel configuration. Kconfig drops a
# setting silently when a dependency is missing, and a kernel that quietly lacks an option is
# found much later, as a boot that hangs.
#
#   check-config.sh config.fragment .config
set -eu

fragment="$1"
config="$2"
status=0

while IFS= read -r line; do
    case "$line" in
        CONFIG_*=*)
            grep -q -x -F -- "$line" "$config" || { echo "missing from the configuration: $line"; status=1; }
            ;;
        "# CONFIG_"*" is not set")
            name="${line#\# }"
            name="${name% is not set}"
            if grep -q -E "^$name=" "$config"; then
                echo "should be off, but is: $(grep -E "^$name=" "$config")"
                status=1
            fi
            ;;
    esac
done < "$fragment"

exit "$status"
