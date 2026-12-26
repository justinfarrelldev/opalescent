# Sourced by the native audit drivers. Their one-use compiler wrappers
# change the artifact key. Keep both the worker and its reports under the
# caller's temporary root, not in the project's persistent native cache.
# Install beneath any per-fixture instrumentation wrappers. The calling
# serial gate owns scratch and its cleanup, including on interruption.
use_fixture_objects() {
    local root=$1 scratch=$2
    export OPAL_FIXTURE_CC=$(command -v cc) OPAL_FIXTURE_OBJECTS="$scratch/objects"
    mkdir "$OPAL_FIXTURE_OBJECTS" "$scratch/driver"
    ln -s "$root/scripts/async_fixture_link.py" "$scratch/driver/cc"
    export PATH="$scratch/driver:$PATH"
}

run_native_fixture() {
    local scratch=$1 limit=$2 compiler=$3 project=$4 staged status=0
    staged=$(mktemp -d "$scratch/suite.XXXXXXXX") || return 2
    cp -R "$project/opal.toml" "$project/tests" "$staged/" || return 2
    if [[ -d $project/src ]]; then cp -R "$project/src" "$staged/" || return 2; fi
    timeout "$limit" "$compiler" test --root "$staged" || status=$?
    rm -rf "$staged" || return 2
    return "$status"
}
