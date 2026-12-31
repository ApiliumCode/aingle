"""Provision a private group of reciprocal Córtex witnesses without a registry."""

import argparse
import datetime
import ipaddress
import json
import os
import re
import secrets
from pathlib import Path

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, ed25519
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

HEX = re.compile(r"[0-9a-f]{64}")

PEM = serialization.Encoding.PEM


def check(ok, reason):
    if not ok:
        raise ValueError(reason)


def signer(home, public_key=None):
    anchor = home / "studio-anchor.json"
    if anchor.exists():
        key = json.loads(anchor.read_bytes())["signer"]
        check(
            not public_key or key == public_key,
            "Córtex signing key differs from the workspace",
        )
    elif public_key:
        key = public_key
    else:
        key = (home / "group" / "node.pub").read_text(encoding="ascii").strip()
    check(HEX.fullmatch(key), "Invalid Córtex public key")
    return key


def name(key):
    return x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, key)])


def dns(key):
    return key[:32] + "." + key[32:] + ".witness.invalid"


def network_key(folder, create=False):
    path = folder / "network.key"
    if create and not path.exists():
        fd = os.open(
            path,
            os.O_CREAT | os.O_EXCL | os.O_WRONLY | getattr(os, "O_BINARY", 0),
            0o600,
        )
        with os.fdopen(fd, "wb") as file:
            file.write(secrets.token_bytes(32))
    key = ed25519.Ed25519PrivateKey.from_private_bytes(path.read_bytes())
    return key.public_key().public_bytes_raw().hex()


def request(home, public_key=None, internet=False):
    """The node signing seed is never opened. TLS keys stay on their original host."""
    own = signer(home, public_key)
    folder = home / "group"
    folder.mkdir(mode=0o700, parents=True, exist_ok=True)
    pub = folder / "node.pub"
    if pub.exists():
        check(pub.read_text(encoding="ascii").strip() == own, "Node identity changed")
    else:
        pub.write_text(own, encoding="ascii")
    path = folder / "key.pem"
    if path.exists():
        tls = serialization.load_pem_private_key(path.read_bytes(), password=None)
    else:
        tls = ec.generate_private_key(ec.SECP384R1())
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "wb") as file:
            file.write(
                tls.private_bytes(
                    PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()
                )
            )
    builder = x509.CertificateSigningRequestBuilder().subject_name(name(own))
    if internet:
        uri = x509.UniformResourceIdentifier(
            "urn:aingle:libp2p:" + network_key(folder, True)
        )
        builder = builder.add_extension(x509.SubjectAlternativeName([uri]), False)
    digest = hashes.SHA384() if tls.key_size == 384 else hashes.SHA256()
    csr = builder.sign(tls, digest)
    out = folder / (own + ".csr")
    out.write_bytes(csr.public_bytes(PEM))
    return out


def issue(requests, output, threshold, discovery_port=49137):
    """The operator authenticates CSRs out of band. There is no online issuer."""
    check(
        2 <= len(requests) <= 9 and 1 <= threshold < len(requests),
        "Invalid group size or threshold",
    )
    check(1 <= discovery_port <= 65535, "Invalid discovery port")
    entries = {}
    network = {}
    for path in requests:
        csr = x509.load_pem_x509_csr(path.read_bytes())
        key = csr.subject.get_attributes_for_oid(NameOID.COMMON_NAME)[0].value
        pub = csr.public_key()
        check(
            HEX.fullmatch(key) and key not in entries and csr.is_signature_valid,
            "Invalid or duplicate CSR",
        )
        check(
            isinstance(pub, ec.EllipticCurvePublicKey)
            and isinstance(pub.curve, (ec.SECP256R1, ec.SECP384R1)),
            "Expected a P-384 or legacy P-256 TLS request",
        )
        check(all(pub != other for other in entries.values()), "Duplicate TLS key")
        entries[key] = pub
        try:
            alt = csr.extensions.get_extension_for_class(
                x509.SubjectAlternativeName
            ).value
        except x509.ExtensionNotFound:
            continue
        uris = alt.get_values_for_type(x509.UniformResourceIdentifier)
        check(
            len(uris) == 1 and uris[0].startswith("urn:aingle:libp2p:"),
            "Invalid transport identity",
        )
        transport = uris[0].split(":")[-1]
        check(
            HEX.fullmatch(transport) and transport not in network.values(),
            "Invalid or duplicate transport key",
        )
        network[key] = transport
    check(
        not network or network.keys() == entries.keys(),
        "All members must request Internet transport together",
    )
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    now = datetime.datetime.now(datetime.UTC)
    ca = ec.generate_private_key(ec.SECP384R1())
    issuer = name("Cortex witness group")

    def builder(subject, pub, is_ca):
        return (
            x509.CertificateBuilder()
            .subject_name(subject)
            .issuer_name(issuer)
            .public_key(pub)
            .serial_number(x509.random_serial_number())
            .not_valid_before(now - datetime.timedelta(minutes=5))
            .not_valid_after(now + datetime.timedelta(days=365))
            .add_extension(
                x509.BasicConstraints(ca=is_ca, path_length=0 if is_ca else None),
                critical=True,
            )
        )

    root = builder(issuer, ca.public_key(), True).sign(ca, hashes.SHA384())
    (output / "ca.pem").write_bytes(root.public_bytes(PEM))
    for own, pub in entries.items():
        leaf = (
            builder(name(own), pub, False)
            .add_extension(x509.SubjectAlternativeName([x509.DNSName(dns(own))]), False)
            .add_extension(
                x509.ExtendedKeyUsage(
                    [ExtendedKeyUsageOID.CLIENT_AUTH, ExtendedKeyUsageOID.SERVER_AUTH]
                ),
                False,
            )
            .sign(ca, hashes.SHA384())
        )
        (output / (own + ".pem")).write_bytes(leaf.public_bytes(PEM))
    policy = {
        "members": sorted(entries),
        "threshold": threshold,
        "discovery_port": discovery_port,
    }
    if network:
        (output / "network.json").write_text(
            json.dumps(network, sort_keys=True), encoding="utf-8"
        )
    (output / "policy.json").write_text(json.dumps(policy, indent=2), encoding="utf-8")


def join(
    home,
    bundle,
    listen,
    renew=False,
    *,
    internet=None,
    seeds=(),
    relay=False,
    advertise=None,
):
    own = signer(home)
    ip, port = listen.rsplit(":", 1)
    addr = ipaddress.IPv4Address(ip)
    check(
        (
            addr.is_loopback
            or addr.is_link_local
            or any(
                addr in ipaddress.ip_network(net)
                for net in ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"]
            )
        )
        and 0 <= int(port) <= 65535,
        "Use a private IPv4 interface",
    )
    folder = home / "group"
    out = folder / "group.json"
    check(out.exists() == renew, "Use --renew only for an existing group")
    policy = json.loads((bundle / "policy.json").read_bytes())
    check(
        set(policy) == {"members", "threshold", "discovery_port"}
        and own in policy["members"],
        "Invalid group policy",
    )
    contacts = {}
    if renew:
        previous = json.loads(out.read_bytes())
        check(
            previous["signer"] == own
            and sorted(previous["members"]) == sorted(policy["members"])
            and previous["threshold"] == policy["threshold"],
            "Renewal cannot change membership or threshold",
        )
        contacts = previous.get("contacts", {})
        if "internet" in previous:
            policy["internet"] = previous["internet"]
            check(
                json.loads((bundle / "network.json").read_bytes())
                == policy["internet"]["keys"],
                "Unexpected libp2p keys",
            )
    check(
        internet or not (seeds or relay or advertise),
        "Supply --internet-listen for network options",
    )
    if internet:
        keys = json.loads((bundle / "network.json").read_bytes())
        check(
            set(keys) == set(policy["members"]) and keys[own] == network_key(folder),
            "Mismatched network credentials",
        )
        policy["internet"] = {
            "keys": keys,
            "listen": internet,
            "seeds": list(seeds),
            "relay": relay,
            "advertise": advertise,
        }
    ca = (bundle / "ca.pem").read_bytes()
    cert = (bundle / (own + ".pem")).read_bytes()
    leaf = x509.load_pem_x509_certificate(cert)
    leaf.verify_directly_issued_by(x509.load_pem_x509_certificate(ca))
    check(
        leaf.not_valid_before_utc
        <= datetime.datetime.now(datetime.UTC)
        < leaf.not_valid_after_utc,
        "TLS certificate is not currently valid",
    )
    tls = serialization.load_pem_private_key(
        (folder / "key.pem").read_bytes(), password=None
    )
    check(
        leaf.public_key() == tls.public_key() and leaf.subject == name(own),
        "Mismatched node credentials",
    )
    names = leaf.extensions.get_extension_for_class(x509.SubjectAlternativeName).value
    check(names.get_values_for_type(x509.DNSName) == [dns(own)], "Invalid peer name")
    (folder / "ca.pem").write_bytes(ca)
    (folder / "cert.pem").write_bytes(cert)
    policy.update(signer=own, listen=listen, contacts=contacts)
    tmp = out.with_suffix(".tmp")
    tmp.write_text(json.dumps(policy, indent=2), encoding="utf-8")
    tmp.replace(out)
    return out


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    create = commands.add_parser(
        "request", help="Create this node's public TLS request"
    )
    create.add_argument("--workspace", type=Path, required=True)
    create.add_argument(
        "--internet",
        action="store_true",
        help="Generate an independent libp2p identity",
    )
    create.add_argument(
        "--public-key", help="Córtex node signing key for a headless installation"
    )
    approve = commands.add_parser(
        "issue", help="Approve independently verified public requests offline"
    )
    approve.add_argument("requests", type=Path, nargs="+")
    approve.add_argument("--threshold", type=int, required=True)
    approve.add_argument("--output", type=Path, required=True)
    approve.add_argument("--discovery-port", type=int, default=49137)
    install = commands.add_parser("join", help="Install a trusted group bundle")
    install.add_argument("--workspace", type=Path, required=True)
    install.add_argument("--bundle", type=Path, required=True)
    install.add_argument(
        "--renew",
        action="store_true",
        help="Replace TLS certificates for the same membership",
    )
    install.add_argument(
        "--listen",
        required=True,
        help="Local private IPv4 and port, for example 192.168.1.5:0",
    )
    install.add_argument(
        "--internet-listen", help="Enable libp2p on IP:port (both UDP and TCP)"
    )
    install.add_argument(
        "--seed",
        action="append",
        default=[],
        help="Contact link from another group member",
    )
    install.add_argument(
        "--relay",
        action="store_true",
        help="Volunteer to relay connections within the group",
    )
    install.add_argument(
        "--advertise", help="Reachable public IP:port for incoming connections"
    )
    args = parser.parse_args()
    if args.command == "request":
        print(request(args.workspace, args.public_key, args.internet))
    elif args.command == "issue":
        issue(args.requests, args.output, args.threshold, args.discovery_port)
        print(args.output)
    else:
        print(
            join(
                args.workspace,
                args.bundle,
                args.listen,
                args.renew,
                internet=args.internet_listen,
                seeds=args.seed,
                relay=args.relay,
                advertise=args.advertise,
            )
        )
