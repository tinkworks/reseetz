# The user's signing key

The client signs each capture with an Ed25519 key, so a receipt shows who submitted it. The key is
yours: it is made on your machine, stays there, and only its public half is ever shared.

## Create it

```bash
reseetz key new            # writes ~/.config/reseetz/key.pk8, prints the public key (64 hex digits)
reseetz key new --file F   # or another path; RESEETZ_KEY_FILE sets the default
```

The file is PKCS#8 Ed25519, created with mode 0600 from the first byte (`reseetz_tls::keyfile`). A
second run refuses and leaves the file as it was; the command never overwrites. On a host with no
Unix file modes (Windows) nothing is written and the command fails: a key that can't be restricted
is not made.

## Load it

`reseetz_tls::userkey::load` is what the proxy uses. It checks the file's mode before reading it
and refuses a key that group or others can access (`chmod 600 <file>` fixes it). It also refuses a
file that is not a PKCS#8 Ed25519 key. The private key is never printed, logged or put in an error;
only the public key is shown (`reseetz key show`).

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
