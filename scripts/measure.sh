#!/bin/sh
# Builds the WebUI in its self-measuring mode and serves it to the network. Open the address it prints on the
# machine to measure, keep the tab in front, and read the results after about a minute; no hub is needed.
set -eu
cd "$(dirname "$0")/../webui"

npx vite build --mode measure --outDir dist-measure --emptyOutDir
exec npx vite preview --outDir dist-measure --host --port "${PORT:-5174}" --strictPort
