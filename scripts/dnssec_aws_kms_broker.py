#!/usr/bin/env python3
"""AWS KMS wrapping adapter for the DNSSEC Unix broker protocol on Linux."""

import argparse
import base64
import sys
import logging
import os
from pathlib import Path
import re
import signal
import socket
import socketserver
import stat
import struct
import threading

KEY_ARN = re.compile(r"arn:aws(?:-[a-z]+)*:kms:([a-z0-9-]+):\d{12}:key/[a-f0-9-]+")
MAX_FRAME = 65536
MAX_PLAINTEXT = 4096
SIGNING_ALGORITHMS = {
    13: (32, "ECC_NIST_P256", "ECDSA_SHA_256"),
    14: (48, "ECC_NIST_P384", "ECDSA_SHA_384"),
}


class KmsProvider:
    def __init__(self, client, active_key, read_keys, deployment, signing_keys):
        self.client = client
        self.active_key = active_key
        self.read_keys = frozenset(read_keys) | ({active_key} if active_key else set())
        self.signing_keys = frozenset(signing_keys)
        self.context = {"Purpose": "outis-dnssec-key-v1", "Deployment": deployment}

    def seal(self, plaintext):
        if not self.active_key or not 0 < len(plaintext) <= MAX_PLAINTEXT:
            raise ValueError("invalid plaintext length")
        result = self.client.encrypt(
            KeyId=self.active_key, Plaintext=plaintext,
            EncryptionContext=self.context, EncryptionAlgorithm="SYMMETRIC_DEFAULT",
        )
        if result["KeyId"] != self.active_key:
            raise ValueError("unexpected wrapping key")
        arn = self.active_key.encode("ascii")
        return struct.pack("!H", len(arn)) + arn + result["CiphertextBlob"]

    def open(self, envelope):
        (arn_length,) = struct.unpack("!H", envelope[:2])
        end = arn_length + 2
        if end >= len(envelope):
            raise ValueError("missing KMS ciphertext")
        arn = envelope[2:end].decode("ascii")
        if arn not in self.read_keys:
            raise ValueError("unapproved wrapping key")
        result = self.client.decrypt(
            KeyId=arn, CiphertextBlob=envelope[end:],
            EncryptionContext=self.context, EncryptionAlgorithm="SYMMETRIC_DEFAULT",
        )
        if result["KeyId"] != arn or not 0 < len(result["Plaintext"]) <= MAX_PLAINTEXT:
            raise ValueError("invalid KMS response")
        return result["Plaintext"]

    def sign(self, request):
        from cryptography.hazmat.primitives.asymmetric.utils import decode_dss_signature

        algorithm, length = struct.unpack("!BH", request[:3])
        size, _, signing_algorithm = SIGNING_ALGORITHMS[algorithm]
        end = length + 3
        arn = request[3:end].decode("ascii")
        digest = request[end:]
        if arn not in self.signing_keys or len(digest) != size:
            raise ValueError("unapproved signing key or digest")
        result = self.client.sign(
            KeyId=arn, Message=digest, MessageType="DIGEST",
            SigningAlgorithm=signing_algorithm,
        )
        if result["KeyId"] != arn or result["SigningAlgorithm"] != signing_algorithm:
            raise ValueError("unexpected signing key")
        r, s = decode_dss_signature(result["Signature"])
        if r <= 0 or s <= 0:
            raise ValueError("invalid signature")
        return r.to_bytes(size, "big") + s.to_bytes(size, "big")

    def reference(self, arn):
        from cryptography.hazmat.primitives.asymmetric.ec import EllipticCurvePublicKey
        from cryptography.hazmat.primitives.serialization import load_der_public_key

        result = self.client.get_public_key(KeyId=arn)
        if result["KeyId"] != arn or result["KeyUsage"] != "SIGN_VERIFY":
            raise ValueError("unexpected signing key")
        for algorithm, (size, spec, signing_algorithm) in SIGNING_ALGORITHMS.items():
            if result["KeySpec"] == spec and signing_algorithm in result["SigningAlgorithms"]:
                key = load_der_public_key(result["PublicKey"])
                if not isinstance(key, EllipticCurvePublicKey) or key.key_size != size * 8:
                    break
                public = key.public_numbers()
                wire = public.x.to_bytes(size, "big") + public.y.to_bytes(size, "big")
                return (b"OUTIS-DNSSEC-REFERENCE\0\x01"
                        + f"{algorithm}\n{arn}\n".encode("ascii")
                        + base64.b64encode(wire) + b"\n")
        raise ValueError("unsupported signing key specification")


class RequestHandler(socketserver.StreamRequestHandler):
    timeout = 2

    def handle(self):
        try:
            _, uid, _ = struct.unpack("3i", self.connection.getsockopt(
                socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i"),
            ))
            magic, operation, length = struct.unpack("!5sBI", self.rfile.read(10))
            if magic != b"ODKS\x01" or not 0 < length <= MAX_FRAME:
                raise ValueError("invalid frame")
            if operation == 1 and uid in self.server.seal_uids:
                operation = self.server.provider.seal
            elif operation == 2 and uid in self.server.open_uids:
                operation = self.server.provider.open
            elif operation == 3 and uid in self.server.sign_uids:
                operation = self.server.provider.sign
            else:
                raise PermissionError("operation denied")
            payload = self.rfile.read(length)
            if len(payload) != length:
                raise ValueError("truncated request")
            result = operation(payload)
            if not 0 < len(result) <= MAX_FRAME:
                raise ValueError("invalid response length")
            self.wfile.write(struct.pack("!BI", 0, len(result)) + result)
        except Exception:
            # Neither provider exception detail nor key bytes are loggable.
            logging.warning("DNSSEC broker request rejected")
            try:
                self.wfile.write(struct.pack("!BI", 1, 0))
            except OSError:
                pass


class Broker(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    daemon_threads = True

    def __init__(self, path, provider, seal_uids, open_uids, sign_uids):
        self.provider = provider
        self.seal_uids = frozenset(seal_uids)
        self.open_uids = frozenset(open_uids)
        self.sign_uids = frozenset(sign_uids)
        self.slots = threading.BoundedSemaphore(8)
        super().__init__(str(path), RequestHandler)

    def process_request(self, request, client_address):
        if not self.slots.acquire(blocking=False):
            self.shutdown_request(request)
            return
        try:
            super().process_request(request, client_address)
        except Exception:
            self.slots.release()
            raise

    def process_request_thread(self, request, client_address):
        try:
            super().process_request_thread(request, client_address)
        finally:
            self.slots.release()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--socket", type=Path)
    mode.add_argument("--export-reference", metavar="KEY_ARN")
    parser.add_argument("--key-arn")
    parser.add_argument("--read-key-arn", action="append", default=[])
    parser.add_argument("--sign-key-arn", action="append", default=[])
    parser.add_argument("--deployment")
    parser.add_argument("--seal-uid", type=int, action="append", default=[])
    parser.add_argument("--open-uid", type=int, action="append", default=[])
    parser.add_argument("--sign-uid", type=int, action="append", default=[])
    args = parser.parse_args()
    arns = [arn for arn in [args.key_arn, args.export_reference,
                            *args.read_key_arn, *args.sign_key_arn] if arn]
    matches = [KEY_ARN.fullmatch(arn) for arn in arns]
    if not matches or not all(matches) or len({match[1] for match in matches}) != 1:
        parser.error("use immutable KMS key ARNs from the same region")
    if args.socket:
        if not (args.key_arn or args.read_key_arn or args.sign_key_arn):
            parser.error("configure at least one broker key")
        if (args.key_arn or args.read_key_arn) and not re.fullmatch(
            r"[a-zA-Z0-9_.-]{1,128}", args.deployment or ""
        ):
            parser.error("wrapping requires a valid deployment identifier")
        if args.seal_uid and not args.key_arn:
            parser.error("seal authorization requires a wrapping key")
        if not args.socket.is_absolute():
            parser.error("socket path must be absolute")
        parent = args.socket.parent.lstat()
        if not stat.S_ISDIR(parent.st_mode) or parent.st_mode & 0o022:
            parser.error("socket directory must be protected")

    import boto3
    from botocore.config import Config

    client = boto3.client(
        "kms", region_name=matches[0][1],
        config=Config(
            connect_timeout=1, read_timeout=2, retries={"total_max_attempts": 1},
            ignore_configured_endpoint_urls=True,
        ),
    )
    provider = KmsProvider(client, args.key_arn, args.read_key_arn, args.deployment, args.sign_key_arn)
    if args.export_reference:
        sys.stdout.buffer.write(provider.reference(args.export_reference))
        return
    os.umask(0o077)

    def stop(_signal, _frame):
        raise SystemExit(0)

    signal.signal(signal.SIGTERM, stop)
    with Broker(args.socket, provider, args.seal_uid, args.open_uid, args.sign_uid) as broker:
        identity = args.socket.lstat()
        try:
            args.socket.chmod(0o660)
            broker.serve_forever()
        finally:
            if args.socket.exists() and args.socket.lstat().st_ino == identity.st_ino:
                args.socket.unlink()


if __name__ == "__main__":
    main()
