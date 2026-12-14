- Template updates: a project made with `scripts/template/init.py` records where it came from in
  `.template.toml`, and `scripts/template/update.sh` lists the template's later changes to the
  shared build, CI and script files, then applies them renamed to the project (`--patch | git
  apply --reject`).
