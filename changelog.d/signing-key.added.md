- `reseetz key new` creates the Ed25519 key that signs captures, readable only by you, in a
  directory only you can write, and never replaces an existing one. A crash while it writes leaves
  no half-written key; a leftover or cut-short file gets an error that says how to recover.
  `reseetz key show` prints the public key and refuses a key file or directory that others can
  access, or a symlink.
