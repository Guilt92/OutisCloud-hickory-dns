# DNSSEC key backup and recovery

This procedure keeps the private-key tree and the matching public DNSSEC
metadata together. It never overwrites a live key directory or database. Run
recovery into an isolated environment first; an operator must verify the pair
before configuring it for service.

## Create a paired recovery set

Use the same maintenance window and recovery point for the PostgreSQL backup
and key archive. DNSSEC key create, rollover, completion, and disable actions
must not run while the pair is being captured. The recovery verifier compares
the encrypted metadata snapshot with the restored database and refuses to
accept a mismatched pair.

```sh
umask 077
install -d -m 0700 "$RECOVERY_DIR"
pg_dump "$DATABASE_URL" --format=custom --file="$RECOVERY_DIR/control-db.dump"
DATABASE_URL="$DATABASE_URL" cargo run -p control_api --bin dnssec-recovery -- \
  backup "$DNSSEC_KEY_DIR" "$RECOVERY_DIR/dnssec-keys.enc" "$DNS_NAMED_TOML"
sha256sum "$RECOVERY_DIR/control-db.dump" "$RECOVERY_DIR/dnssec-keys.enc" \
  > "$RECOVERY_DIR/SHA256SUMS"
chmod 0600 "$RECOVERY_DIR"/*
```

The key archive is authenticated and encrypted with AES-256-GCM. The wrapping
key is loaded from `DNSSEC_KEY_ENCRYPTION_KEY` or the private mounted
`DNSSEC_KEY_ENCRYPTION_KEY_FILE`; keep it in a secret manager separate from
this recovery set. The manifest contains public key material and operational
metadata, and is encrypted inside the key archive. Store the database dump,
archive (which also contains the authenticated `named.toml`), checksums, and recovery
key in separate protected locations according to the organization's escrow
policy. Verify checksums after copying the set off host.

## Isolated restore drill

1. Verify the recovery set checksums with `cd "$RECOVERY_DIR" && sha256sum --check SHA256SUMS`.
2. Restore `control-db.dump` to a fresh isolated PostgreSQL database, never to
   an existing database.
3. Restore the encrypted key archive to a new, empty directory:

   ```sh
   cargo run -p hickory-key-store --bin dnssec-key-backup -- \
     restore "$RECOVERY_DIR/dnssec-keys.enc" "$RESTORE_KEY_DIR"
   ```

4. Compare the restored database to the encrypted metadata snapshot and check
   active key files:

   ```sh
   DATABASE_URL="$RESTORED_DATABASE_URL" cargo run -p control_api --bin dnssec-recovery -- \
     verify "$RESTORE_KEY_DIR"
   ```

   This checks zone IDs/domains and proof settings, key tags, algorithms,
   public keys, statuses, key paths, and the restored `named.toml` digest against
   the manifest, then confirms each active/prepublished key exists and decrypts. It fails closed if the
   database dump and key archive came from different metadata states.
5. Generate configuration from the restored database and key directory. Run
   DNSKEY, CDS/CDNSKEY, and signed-answer checks against an isolated listener;
   use an independent validator with a test trust anchor. Do not change parent
   DS records during a recovery drill.
6. Record measured restore time and the age of the database snapshot. A restore
   is not complete until the restored server answers and validates correctly.

The restore command refuses an existing destination and applies restrictive
directory/file permissions. It does not modify a database or activate keys;
this lets an operator compare both halves and obtain a second-person review
before service activation.

## Suspected key compromise

Treat the signing key as compromised if private material or its wrapping key
may have escaped. Restrict access to the affected key store and preserve
security logs. Use the authenticated rollover flow to publish a replacement
key and both old/new DS expectations, validate the new signed zone, and
coordinate removal of the compromised DS with the parent operator after the
replacement DS is visible. Do not disable signing or retire the old key while
the parent still publishes its DS: validating resolvers would see a broken
chain. If the parent cannot promptly replace the compromised DS, escalate to
the parent operator and incident lead; this service cannot change registrar
delegation automatically. Rebuild affected secrets from the verified recovery
set only after the compromised wrapping key has been replaced through the
deployment's secret-management process.

## Managed wrapping provider

Set `DNSSEC_KEY_BROKER_SOCKET` on both the control API and the authoritative
signer to the same deployment-managed Unix socket. Use a protected absolute
directory with no group or other write access. Restrict socket access to the
broker and the signing workload identities. Use separate socket authorization
for services that need to wrap keys and services that only need to unwrap.
The envelope client refuses plaintext keys in managed mode and requires the
broker to open a managed envelope. Keep a distinct private mounted backup key
for the existing recovery-archive format. Preserve the old wrapping key until
all old-format keys and backup retention windows are accounted for.

Protocol version 1 sends the bytes `ODKS`, version byte `1`, one operation byte
(`1` for seal, `2` for open), a four-byte network-order payload size, and the
payload. The broker replies with a status byte (`0` for success), a four-byte
network-order payload size, and the result. Successful bodies are 1–65536 bytes.
One connection handles one request. Transport or provider errors fail closed.
Use authenticated encryption with a deployment- and purpose-specific context,
bind decryption to approved immutable KMS key identities, and return a
self-describing encrypted envelope that supports rotation of those identities.
The broker must authorize local peers, bound concurrency and duration, and
keep key material, credentials, and request bodies out of logs. Mount the
broker socket and supply a workload identity with only the required Encrypt
and Decrypt grants on the selected key. Restrict network access to the KMS
endpoint and verify KMS audit events using the deployed identity.

Use `rewrap-dnssec-keys SOURCE NEW OLD_KEY_FILE --managed` to prepare a new
tree from local encrypted files. It authenticates source keys and verifies
each broker seal/open round trip before installation. Verify the paired
database recovery and signed-wire chain before activating the new tree.
Managed archives still require a broker authorized for the archived KMS key
versions. Test denied permissions, provider outage, provider key rotation,
recovery with archived versions, and fail-closed signer startup before rollout.

## Non-exporting signing keys

Managed wrapping and provider signing are separate. A DNSSEC signing reference
contains an immutable key handle, a DNSSEC algorithm and the public DNSKEY
bytes. Hickory's provider adapter sends only an RRset digest to the signing
broker and receives a fixed-width DNSSEC signature. The control API verifies
proof of possession before installing the reference. Recovery also requests a
fresh signature and compares the public key and key tag with the restored
database.

For AWS, provision asymmetric `SIGN_VERIFY` keys with `ECC_NIST_P256` or
`ECC_NIST_P384`. Give the export identity GetPublicKey and the broker identity
Sign on the specific ARNs. Run the existing broker with `--sign-key-arn` for
each trusted key and `--sign-uid` for the signer and provisioner identities.
The signing adapter uses Python Boto3 and cryptography. Export the public
reference with `--export-reference KEY_ARN`. Stage it as
`DOMAIN.ALGORITHM_NUMBER.reference` in a protected absolute directory mounted
to the API as `DNSSEC_SIGNING_REFERENCES_DIR`. Set
`DNSSEC_SIGNING_BROKER_SOCKET` on API, signer, and recovery processes. When the
reference directory is enabled, new API keys require a pre-provisioned
reference. Existing software keys continue to load and can be rolled over.
Stage a different provider key before each replacement, and retain access to
the saved live handles through the recovery window. AWS uses the matching hash
with its DIGEST API and the broker converts DER ECDSA output to DNSSEC format.
[AWS KMS Sign](https://docs.aws.amazon.com/boto3/latest/reference/services/kms/client/sign.html)
[AWS KMS GetPublicKey](https://docs.aws.amazon.com/boto3/latest/reference/services/kms/client/get_public_key.html)

For another HSM, broker operation 3 takes an algorithm byte, a two-byte
network-order handle length, the ASCII handle, and SHA-256 or SHA-384 digest.
The response body must be the fixed-width unsigned, big-endian `r || s` pair.
Provider operators must enforce handle authorization and support independent
wire validation, recovery, rate limits and provider outage drills before use.

## Scheduled retirement and emergency rollover

Use a dedicated DNSSEC-validating recursive resolver reachable on the API
process's loopback interface (the same network namespace in containers). Its authenticated-data flag is trusted for this
operation. Restrict its socket and host access and configure validation for
the actual delegation chain. Set `DNSSEC_RETIRE_RESOLVER` and
`DNSSEC_RETIRE_CACHE_SECONDS` only after establishing a ceiling for the old and
new parent DS and child DNSKEY TTLs, including any resolver serve-stale exposure.
Use the same ceiling across replicas. Keep the replacement DS stable at the
parent once the old DS is withdrawn. The worker requires repeated replacement-
only parent DS and dual DNSKEY observations, resets timing on failures or gaps,
and keeps the retired private key available for recovery.

For suspected compromise, start **Emergency rollover** with the active key
tag and incident reference. It starts immediate replacement publication or
reuses the current replacement. Publish the replacement DS at the registrar,
validate the chain, remove the compromised DS, and allow cached DS and DNSKEY
records to expire before retirement. If the replacement is compromised too,
use the compromise recovery procedure and coordinate with the parent operator.

For AWS, run `scripts/dnssec_aws_kms_broker.py` on Linux with Boto3 under a
dedicated workload identity and use a symmetric `ENCRYPT_DECRYPT` key.
Supply `--key-arn` with the immutable key ARN, `--deployment` with a stable
non-secret identifier, and any retained keys with `--read-key-arn`.
Grant Encrypt on the current key and Decrypt on the current and retained
keys, conditioned on the broker's `Purpose` and `Deployment` encryption
context. Authorize the API UID with `--seal-uid` and the signer and recovery
UIDs with `--open-uid`. Set the socket directory's group to the relevant
workload group and provision its lifecycle with the service manager. The
broker verifies Linux peer UIDs and accepts only up to 4096 plaintext bytes.
[AWS KMS Encrypt](https://docs.aws.amazon.com/boto3/latest/reference/services/kms/client/encrypt.html)
[AWS KMS Decrypt](https://docs.aws.amazon.com/boto3/latest/reference/services/kms/client/decrypt.html)
