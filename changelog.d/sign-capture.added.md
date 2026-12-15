- `reseetz proxy` now signs each capture at capture time with the signing key and writes its v1
  receipt, with the salts needed to disclose its bodies kept beside it, into the receipt
  directory, never overwriting an existing file. A capture the receipt format cannot encode gets
  no receipt and is counted by reason; signing never changes or fails the proxied exchange.
