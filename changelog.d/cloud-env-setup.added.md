- `scripts/cloud-env-setup.sh` sets up a fresh Linux VM, container or cloud agent: system
  libraries, the pinned toolchain and every tool at CI's version (ci/tools.txt; downloaded
  tarballs checked against ci/tools.sha256), then warms the cargo caches. Safe to re-run;
  `.devcontainer/` runs it.
