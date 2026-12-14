- Low-disk mode for small VMs and cloud agents: `RESEETZ_LOW_DISK=1` (or under 20 GB free or 8 GB of
  RAM) builds without incremental output or debuginfo, caps build jobs by RAM, prunes
  `target/*/incremental`, and fails early with "N GB free, need M" instead of a full disk
  mid-link. `scripts/check.sh` runs the gates in it, and `scripts/cloud-env-setup.sh` switches it
  on for the VM it sets up.
