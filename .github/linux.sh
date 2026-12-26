#!/usr/bin/env bash
# Installs the packages named on GitHub's Linux machines.
set -euo pipefail

# The machine is thrown away after the job: no need to wait for the disk at every file.
echo force-unsafe-io | sudo tee /etc/dpkg/dpkg.cfg.d/unsafe-io >/dev/null
sudo apt-get update
sudo apt-get install -y "$@"
