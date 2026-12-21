#!/bin/sh
# Fetch SingleStepTests/spc700 into /var/tmp/snes-tests/spc700 (not committed).
set -e
mkdir -p /var/tmp/snes-tests
[ -d /var/tmp/snes-tests/spc700 ] || git clone --depth 1 https://github.com/SingleStepTests/spc700 /var/tmp/snes-tests/spc700
