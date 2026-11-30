# Rotate a UEFI Secure Boot signing key

Have the target’s STATE recovery password and console access before changing
`db`. A `db` change can invalidate TPM automatic unlock. Keep the private
keys on the signer. `KEK` names the directory containing the target’s
enrolled `KEK.crt` and matching `KEK.key`; `NEW_CERT` is the new public `db`
certificate.

## Add the new key

On the signer, create an authenticated append:

```sh
cert-to-efi-sig-list -g "$(cat /proc/sys/kernel/random/uuid)" "$NEW_CERT" new.esl
sign-efi-sig-list -a -k "$KEK/KEK.key" -c "$KEK/KEK.crt" db new.esl add-db.auth
```

Copy only `add-db.auth` to the target. As root, back up `db`, append, and
check that both certificates are present:

```sh
efi-readvar -v db -o db-before.esl
efi-updatevar -a -f add-db.auth db
initos efi
```

If the write returns `Operation not permitted` and `lsattr` shows `i`
on the `db` file, temporarily clear that flag for the authenticated write:

```sh
DB=/sys/firmware/efi/efivars/db-d719b2cb-3d3a-4596-a3bc-dad00e67656f
(trap 'chattr +i "$DB"' EXIT; chattr -i "$DB" && efi-updatevar -a -f add-db.auth db)
```

## Move boot slots to the new key

[Sign a release](1-sign.md) with the new key and
[upgrade and boot](2-boot-upgrade.md) the target. If TPM unlock fails,
use the STATE recovery password. Update the other slot too if it is your
fallback.

## Retire the old key

Only after confirming a new-key boot and a usable fallback, build
`keep.esl` from exactly the certificates you want to keep (`new.esl` if
there is only one). On the signer, set `TIMESTAMP` to a UTC time strictly
newer than the last authenticated `db` update:

```sh
sign-efi-sig-list -t "$TIMESTAMP" -k "$KEK/KEK.key" -c "$KEK/KEK.crt" db keep.esl replace-db.auth
```

Copy `replace-db.auth` to the target and run as root. Omit `-a` for this
replacement:

```sh
efi-updatevar -f replace-db.auth db
initos efi
```

If `db` is immutable, use the same temporary flag change as above, with
the replacement command and no `-a`.
