#!/usr/bin/env bash
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"
git config core.hooksPath build-tools/hooks
echo "git hooks path set to build-tools/hooks"
