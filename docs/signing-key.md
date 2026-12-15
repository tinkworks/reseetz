# The user's signing key

The client signs each capture with an Ed25519 key, so a receipt shows who submitted it. The key is
yours: it is made on your machine, stays there, and only its public half is ever shared.

## Create it

```bash
reseetz key new            # writes ~/.config/reseetz/key.pk8, prints the public key (64 hex digits)
reseetz key new --file F   # or another path; RESEETZ_KEY_FILE sets the default
```

The file is PKCS#8 Ed25519, created with mode 0600 from the first byte (`reseetz_tls::keyfile`). Its
directory is created with mode 0700 (missing parents too). The write is all or nothing: the key goes
to a hidden `.key.pk8.tmp` beside it (`O_EXCL`), is fsynced, is hard-linked to its final name (which
fails if the name is taken, so an existing key is never replaced) and the directory is fsynced, so a
crash leaves either no key or a whole one. A second run refuses and leaves the file as it was. On a host with no
Unix file modes (Windows) nothing is written and the command fails: a key that can't be restricted
is not made.

## Load it

`reseetz_tls::userkey::load` is what the proxy uses. It refuses a key whose directory is not owned
by you or can be written by group or others (`chmod 700 <dir>` fixes it). It opens the file once,
without following a symlink, and checks that same handle: a regular file, owned by you, with no group
or other access (`chmod 600 <file>` fixes it), and small enough to be a key. Only then does it read
it. A file that is not a PKCS#8 Ed25519 key is refused. The private bytes are held in buffers that are
wiped on drop and are never printed, logged or put in an error; only the public key is shown
(`reseetz key show`). Not covered: ring's own copy inside its key pair type, swap and core dumps.

## Recover from an interrupted write

The write above cannot leave a half-written key under the real name. If the process dies at the wrong
moment, you may see one of these:

- **`an earlier key write left .../.key.pk8.tmp`**: the temp file was never given the key's name, so
  it holds no key anyone has used. Delete it and run `reseetz key new` again.
- **`... is not a PKCS#8 Ed25519 key`** (an empty or short `key.pk8`, for example from a file system
  that lost data in a power cut, or from a key written by hand): nothing can be signed with it and
  `key new` still refuses to overwrite. If no receipt you need was signed by it, move it aside
  (`mv key.pk8 key.pk8.bad`) and run `reseetz key new`; send the new public key to your verifiers. If
  you have a backup of the key, restore that instead.

## Share the public key

The public key is the hex that `reseetz key new` and `reseetz key show` print. Give that line to
whoever verifies your receipts (mek's server, a teammate's verifier). It is not secret. To trust
signatures from a key, the verifier lists it, as `ci/attest-signers.txt` does for pre-push
attestations (`<public key hex> <name>`, added through a reviewed change).

## Rotate it

A key is never replaced in place, so a mistaken second `key new` can't destroy the key that signed
your earlier receipts.

1. `reseetz key new --file ~/.config/reseetz/key-2027.pk8` makes the new key.
2. Send its public key to the verifiers and have them trust it alongside the old one.
3. Point the proxy at the new file (`RESEETZ_KEY_FILE`).
4. Once no receipt signed by the old key still needs checking, verifiers drop its public key, and
   you delete the old file.

Receipts signed with the old key keep verifying as long as verifiers still list it. If a key may
have leaked, rotate at once and have verifiers remove the old public key: receipts signed with it
stop verifying, which is the point.
