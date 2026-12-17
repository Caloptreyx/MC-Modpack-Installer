"""Modpack installer for the dev.caloptreyx.modpacks Calagopus extension.

Runs inside the Wings installation container (server files mounted at /mnt/server).
Every input comes from `MPI_*` environment variables set by the extension backend;
the server's own environment (SERVER_JARFILE, ...) and the Wings install status /
progress files are available as well.

Flow: validate inputs, download + verify the pack archive, resolve and stage every
file and loader artifact in a temporary directory (nothing on the server is touched
until all downloads and verifications succeeded), then wipe or replace the previous
installation, apply overrides, install the mod loader, drop client-only mods and
write `.modpack-installer.json` atomically.
"""

import base64
import concurrent.futures
import datetime
import fnmatch
import gzip
import hashlib
import io
import ipaddress
import json
import os
import platform
import re
import shutil
import socket
import ssl
import stat
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import tomllib
import urllib.error
import urllib.parse
import urllib.request
import uuid
import zipfile
from pathlib import Path, PurePosixPath

ROOT = Path(os.environ.get("MPI_ROOT", "/mnt/server"))
WORKDIR = os.environ.get("MPI_WORKDIR", "").strip()
# Container-local ephemeral workspace strictly outside ROOT (/mnt/server).
# Initialized lazily by ensure_tmp_isolated() so attacker-controlled server files
# can never pre-populate or overwrite installer temp dirs, JREs, or loader jars.
TMP = None
MARKER = ROOT / ".modpack-installer.json"
MISSING_FILE = ROOT / "MODPACK-MISSING-FILES.txt"
UPLOAD_ARCHIVE = ".modpack-installer-upload.zip"
INTERNAL_PREFIX = ".modpack-installer"
CONFIG_DIRS = ("config", "defaultconfigs")
MODPACK_NEW_SUFFIX = ".modpack-new"

SOURCE = os.environ.get("MPI_SOURCE", "")
PACK_URL = os.environ.get("MPI_PACK_URL", "")
PACK_SHA1 = os.environ.get("MPI_PACK_SHA1", "").lower()
PROJECT_ID = os.environ.get("MPI_PROJECT_ID", "")
VERSION_ID = os.environ.get("MPI_VERSION_ID", "")
PACK_NAME = os.environ.get("MPI_PACK_NAME", "Modpack")
VERSION_NAME = os.environ.get("MPI_VERSION_NAME", "")
ICON_URL = os.environ.get("MPI_ICON_URL", "")
INSTALL_MODE = os.environ.get("MPI_INSTALL_MODE", "replace")
ACCEPT_EULA = os.environ.get("MPI_ACCEPT_EULA", "0") == "1"
CF_RESOLVED_FILE = os.environ.get("MPI_CF_RESOLVED_FILE", "").strip()
EXCLUDE_PATTERNS = [
    line.strip().lower()
    for line in os.environ.get("MPI_EXCLUDE", "").splitlines()
    if line.strip() and not line.strip().startswith("#")
]
USER_AGENT = os.environ.get("MPI_USER_AGENT", "Caloptreyx/MC-Modpack-Installer")
SERVER_JARFILE = os.environ.get("SERVER_JARFILE", "").strip() or "server.jar"
PROGRESS_FILE = os.environ.get("INSTALL_PROGRESS_FILE", "")
STATUS_FILE = os.environ.get("INSTALL_STATUS_FILE", "")
WORKERS = 8

MODRINTH_API = "https://api.modrinth.com/v2"
MCJARS_API = "https://versions.mcjars.app/api/v2"

# Zip-bomb and memory caps.
MAX_MANIFEST_BYTES = 32 * 1024 * 1024
MAX_MOD_METADATA_BYTES = 2 * 1024 * 1024
MAX_RESPONSE_BYTES = 64 * 1024 * 1024
MAX_EXTRACT_BYTES = 2 * 1024 * 1024 * 1024
MAX_EXTRACT_FILES = 20_000
MAX_DECOMPRESSION_RATIO = 100
RATIO_CHECK_MIN_BYTES = 16 * 1024 * 1024
INSTALLER_TIMEOUT_SECONDS = 600

# Only panel administrators supply this policy; never read it from server files.
# Missing fields retain the historical secure defaults.
SECURITY = json.loads(os.environ.get("MPI_SECURITY", "{}"))
for _limit in (
    "MAX_MANIFEST_BYTES", "MAX_MOD_METADATA_BYTES", "MAX_RESPONSE_BYTES",
    "MAX_EXTRACT_BYTES", "MAX_EXTRACT_FILES", "MAX_DECOMPRESSION_RATIO",
    "RATIO_CHECK_MIN_BYTES", "INSTALLER_TIMEOUT_SECONDS",
):
    if _limit.lower() in SECURITY:
        _value = SECURITY[_limit.lower()]
        if type(_value) is not int or not 1 <= _value <= 1_099_511_627_776:
            raise ValueError(f"invalid security limit: {_limit}")
        globals()[_limit] = _value
REQUEST_TIMEOUT_SECONDS = SECURITY.get("request_timeout_seconds", 120)
if type(REQUEST_TIMEOUT_SECONDS) is not int or not 1 <= REQUEST_TIMEOUT_SECONDS <= 1_099_511_627_776:
    raise ValueError("invalid request timeout")


def policy_enabled(name):
    return SECURITY.get(name, True) is not False

# Download hosts allowed inside a .mrpack (Modrinth modpack format specification).
MRPACK_HOSTS = ("cdn.modrinth.com", "github.com", "raw.githubusercontent.com", "gitlab.com")
MRPACK_DOWNLOAD_HOSTS = MRPACK_HOSTS + (
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "codeload.github.com",
)
CURSEFORGE_HOSTS = ("edge.forgecdn.net", "mediafilez.forgecdn.net", "media.forgecdn.net")
LOADER_HOSTS = (
    "versions.mcjars.app",
    "s3.mcjars.app",
    "mcjars.app",
    "meta.fabricmc.net",
    "maven.fabricmc.net",
    "meta.quiltmc.org",
    "maven.quiltmc.org",
    "maven.minecraftforge.net",
    "files.minecraftforge.net",
    "maven.neoforged.net",
    "piston-meta.mojang.com",
    "piston-data.mojang.com",
    "launchermeta.mojang.com",
    "launcher.mojang.com",
    "libraries.minecraft.net",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
)
ADOPTIUM_HOSTS = (
    "api.adoptium.net",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
)
API_HOSTS = (
    "api.modrinth.com",
    "versions.mcjars.app",
    "meta.fabricmc.net",
)
ALLOWED_REDIRECT_HOSTS = tuple(
    dict.fromkeys(MRPACK_DOWNLOAD_HOSTS + CURSEFORGE_HOSTS + LOADER_HOSTS + ADOPTIUM_HOSTS + API_HOSTS)
)

# Top-level paths that belong to the server operator. Overrides and staged files
# only create them when they do not exist yet, so a pack can ship a starting world
# or server.properties without ever overwriting the ones already in use.
PROTECTED = {
    "server.properties",
    "eula.txt",
    "ops.json",
    "whitelist.json",
    "banned-ips.json",
    "banned-players.json",
    "usercache.json",
    "world",
    "world_nether",
    "world_the_end",
}

# Override and staged entries that only matter to a game client.
CLIENT_OVERRIDES = {
    "resourcepacks",
    "shaderpacks",
    "screenshots",
    "saves",
    "logs",
    "crash-reports",
    "options.txt",
    "optionsof.txt",
    "optionsshaders.txt",
    "servers.dat",
    "servers.dat_old",
}

# Archive metadata files skipped if overrides is normalized to the archive root ("/").
PACK_META_FILES = {"manifest.json", "modlist.html", "modrinth.index.json"}

# Pack-owned directories that are removed before an update when the previous
# install came from a pack as well (stale scripts would otherwise keep running).
REPLACEABLE_SCRIPT_DIRS = ("kubejs", "scripts")

# Well-known client-only mods (mod ids) that crash or misbehave on dedicated
# servers and do not declare themselves as client-only in their metadata.
KNOWN_CLIENT_ONLY = {
    "betterf3",
    "chat_heads",
    "cherishedworlds",
    "citresewn",
    "controlling",
    "ding",
    "drippyloadingscreen",
    "dynamiclightsreforged",
    "embeddium",
    "embeddiumplus",
    "entityculling",
    "fancymenu",
    "fpsreducer",
    "immediatelyfast",
    "iris",
    "legendarytooltips",
    "magnesium",
    "moreculling",
    "mousetweaks",
    "notenoughanimations",
    "oculus",
    "optifine",
    "reeses_sodium_options",
    "rubidium",
    "rubidium_extra",
    "skinlayers3d",
    "sodium",
    "sodiumextra",
    "toastcontrol",
}

RETRYABLE_STATUS = {408, 425, 429, 500, 502, 503, 504}
SENSITIVE_HEADERS = {"authorization", "cookie"}

# CurseForge class ids.
CF_CLASS_MODS = 6
CF_CLASS_RESOURCE_PACKS = 12
CF_CLASS_WORLDS = 17
CF_CLASS_SHADERS = 6552
CF_CLASS_DATAPACKS = 6945


class InstallError(Exception):
    pass


class SecurityError(InstallError):
    """Non-retryable security or validation failure."""


def log(message):
    print(f"[modpack-installer] {message}", flush=True)


def progress(percent, label):
    if not PROGRESS_FILE:
        return
    try:
        with open(PROGRESS_FILE, "w", encoding="utf-8") as handle:
            handle.write(f"{max(0, min(100, int(percent)))}/100 {label}\n")
    except OSError:
        pass


def report_failure(reason):
    if not STATUS_FILE:
        return
    try:
        with open(STATUS_FILE, "w", encoding="utf-8") as handle:
            handle.write(reason.replace("\n", " ")[:250] + "\n")
    except OSError:
        pass


# ----------------------------------------------------------- URL / SSRF safety


def host_of(url):
    return (urllib.parse.urlparse(url).hostname or "").lower()


def host_allowed(url, hosts):
    try:
        parsed = urllib.parse.urlparse(url)
        port = parsed.port
    except ValueError:
        return False
    host = (parsed.hostname or "").lower()
    if (
        parsed.scheme not in (("https",) if policy_enabled("require_https") else ("https", "http"))
        or not host
        or (policy_enabled("block_url_credentials") and (parsed.username is not None or parsed.password is not None))
        or (policy_enabled("restrict_ports") and port not in (None, 443 if parsed.scheme == "https" else 80))
    ):
        return False
    return not policy_enabled("enforce_host_allowlist") or any(host == h or host.endswith("." + h) for h in hosts)


def is_blocked_ip(ip_str):
    addr = ipaddress.ip_address(ip_str.split("%", 1)[0])
    if not policy_enabled("block_non_global_ips"):
        return False
    if isinstance(addr, ipaddress.IPv6Address) and addr.ipv4_mapped:
        addr = addr.ipv4_mapped
    return (
        not addr.is_global
        or addr.is_private
        or addr.is_loopback
        or addr.is_link_local
        or addr.is_multicast
        or addr.is_reserved
        or addr.is_unspecified
    )


def validate_url(url, allowed_hosts=None, resolve_dns=True):
    """Validates a download URL against the administrator's network policy."""
    try:
        parsed = urllib.parse.urlparse(url)
        port = parsed.port
    except ValueError as err:
        raise SecurityError(f"malformed URL: {url!r}") from err

    if parsed.scheme not in (("https",) if policy_enabled("require_https") else ("https", "http")):
        raise SecurityError(f"blocked non-HTTPS URL scheme: {parsed.scheme!r}")
    host = (parsed.hostname or "").lower()
    if not host:
        raise SecurityError("URL has no hostname")
    if policy_enabled("block_url_credentials") and (parsed.username is not None or parsed.password is not None):
        raise SecurityError(f"URL must not contain credentials: {host}")
    if policy_enabled("restrict_ports") and port not in (None, 443 if parsed.scheme == "https" else 80):
        raise SecurityError(f"blocked non-standard HTTPS port {port} on {host}")
    if allowed_hosts is not None and not host_allowed(url, allowed_hosts):
        raise SecurityError(f"download host is not allowed: {host}")

    # Check if host is an IP literal directly.
    try:
        if is_blocked_ip(host):
            raise SecurityError(f"blocked non-global IP address: {host}")
        return parsed
    except ValueError:
        pass

    if resolve_dns:
        try:
            infos = socket.getaddrinfo(host, port or (443 if parsed.scheme == "https" else 80), type=socket.SOCK_STREAM)
        except OSError as err:
            raise urllib.error.URLError(err) from err
        if not infos:
            raise SecurityError(f"host did not resolve to any address: {host}")
        for _, _, _, _, sockaddr in infos:
            ip = sockaddr[0]
            if is_blocked_ip(ip):
                raise SecurityError(f"blocked non-global IP address {ip} for host {host}")
    return parsed


class RejectNonHTTPSHandler(urllib.request.BaseHandler):
    handler_order = 100

    def default_open(self, req):
        scheme = urllib.parse.urlparse(req.full_url).scheme.lower()
        if scheme not in (("https",) if policy_enabled("require_https") else ("https", "http")):
            raise SecurityError(f"blocked non-HTTPS URL scheme: {scheme!r}")
        return None


class SafeHTTPSHandler(urllib.request.HTTPSHandler):
    def __init__(self, allowed_hosts):
        context = ssl.create_default_context()
        if not policy_enabled("verify_tls"):
            context.check_hostname = False
            context.verify_mode = ssl.CERT_NONE
        super().__init__(context=context)
        self.allowed_hosts = allowed_hosts

    def https_open(self, req):
        validate_url(req.full_url, allowed_hosts=self.allowed_hosts)
        prepare_url_credentials(req)
        return super().https_open(req)


class SafeHTTPHandler(urllib.request.HTTPHandler):
    def __init__(self, allowed_hosts):
        super().__init__()
        self.allowed_hosts = allowed_hosts

    def http_open(self, req):
        validate_url(req.full_url, allowed_hosts=self.allowed_hosts)
        prepare_url_credentials(req)
        return super().http_open(req)


def prepare_url_credentials(req):
    """Translate explicitly allowed URL userinfo into HTTP Basic authentication."""
    parsed = urllib.parse.urlsplit(req.full_url)
    if parsed.username is None:
        return
    credentials = f"{urllib.parse.unquote(parsed.username)}:{urllib.parse.unquote(parsed.password or '')}"
    req.add_header("Authorization", "Basic " + base64.b64encode(credentials.encode()).decode("ascii"))
    netloc = parsed.netloc.rsplit("@", 1)[1]
    req.full_url = urllib.parse.urlunsplit(parsed._replace(netloc=netloc))
    req.remove_header("Host")
    req.add_unredirected_header("Host", netloc)


class SafeRedirectHandler(urllib.request.HTTPRedirectHandler):
    max_redirections = SECURITY.get("max_redirects", 10)
    max_repeats = SECURITY.get("max_redirect_repeats", 4)

    def __init__(self, allowed_hosts):
        self.allowed_hosts = allowed_hosts

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        target = urllib.parse.urljoin(req.full_url, newurl)
        validate_url(target, allowed_hosts=self.allowed_hosts)
        new_req = super().redirect_request(req, fp, code, msg, headers, target)
        if new_req is not None and policy_enabled("strip_sensitive_headers") and host_of(target) != host_of(req.full_url):
            for header_dict in (new_req.headers, new_req.unredirected_hdrs):
                for key in list(header_dict.keys()):
                    if key.lower() in SENSITIVE_HEADERS:
                        del header_dict[key]
        return new_req


def build_safe_opener(allowed_hosts=ALLOWED_REDIRECT_HOSTS):
    """Builds an opener enforcing network policy on every request and redirect."""
    opener = urllib.request.OpenerDirector()
    opener.add_handler(RejectNonHTTPSHandler())
    opener.add_handler(SafeHTTPSHandler(allowed_hosts))
    if not policy_enabled("require_https"):
        opener.add_handler(SafeHTTPHandler(allowed_hosts))
    opener.add_handler(SafeRedirectHandler(allowed_hosts))
    opener.add_handler(urllib.request.HTTPErrorProcessor())
    opener.add_handler(urllib.request.HTTPDefaultErrorHandler())
    return opener


def request(url, data=None, headers=None, method=None, timeout=None, allowed_hosts=API_HOSTS):
    """Performs a policy-validated request with retries on transient failures."""
    all_headers = {"User-Agent": USER_AGENT, "Accept": "application/json"}
    all_headers.update(headers or {})
    body = None
    if data is not None:
        body = json.dumps(data).encode("utf-8")
        all_headers["Content-Type"] = "application/json"

    validate_url(url, allowed_hosts=allowed_hosts, resolve_dns=False)
    opener = build_safe_opener(allowed_hosts)

    last_error = None
    for attempt in range(1, 7):
        try:
            req = urllib.request.Request(url, data=body, headers=all_headers, method=method)
            with opener.open(req, timeout=timeout if timeout is not None else REQUEST_TIMEOUT_SECONDS) as response:
                chunks_out = []
                total = 0
                while True:
                    chunk = response.read(256 * 1024)
                    if not chunk:
                        break
                    total += len(chunk)
                    if total > MAX_RESPONSE_BYTES:
                        raise SecurityError(f"response from {host_of(url)} exceeded size limit")
                    chunks_out.append(chunk)
                return b"".join(chunks_out)
        except SecurityError:
            raise
        except urllib.error.HTTPError as err:
            last_error = err
            if err.code not in RETRYABLE_STATUS:
                raise InstallError(f"{method or ('POST' if body else 'GET')} {url} failed with HTTP {err.code}") from err
        except (urllib.error.URLError, TimeoutError, ConnectionError) as err:
            last_error = err
        delay = 15 if isinstance(last_error, urllib.error.HTTPError) and last_error.code == 429 else 2**attempt
        log(f"request to {host_of(url)} failed ({last_error}), retrying in {delay}s ({attempt}/6)")
        time.sleep(delay)
    raise InstallError(f"request to {url} failed: {last_error}")


def get_json(url, headers=None, allowed_hosts=API_HOSTS):
    return json.loads(request(url, headers=headers, allowed_hosts=allowed_hosts))


def post_json(url, data, headers=None, allowed_hosts=API_HOSTS):
    return json.loads(request(url, data=data, headers=headers, method="POST", allowed_hosts=allowed_hosts))


def file_hash(path, algorithm):
    digest = hashlib.new(algorithm)
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def download(
    url,
    destination,
    hashes=None,
    size=None,
    allowed_hosts=ALLOWED_REDIRECT_HOSTS,
    require_hash=False,
    cancel_event=None,
):
    """Downloads a file and applies the administrator's hash and size verification policy."""
    effective_hashes = {alg: exp for alg, exp in (hashes or {}).items() if exp}
    if require_hash and policy_enabled("require_hashes") and not effective_hashes:
        raise SecurityError(f"no cryptographic hash provided for {destination.name}")

    validate_url(url, allowed_hosts=allowed_hosts, resolve_dns=False)
    opener = build_safe_opener(allowed_hosts)
    destination.parent.mkdir(parents=True, exist_ok=True)
    partial = destination.with_name(
        f"{destination.name}.{os.getpid()}.{threading.get_ident()}.{uuid.uuid4().hex[:8]}.part"
    )
    last_error = None
    for attempt in range(1, 7):
        if cancel_event is not None and cancel_event.is_set():
            partial.unlink(missing_ok=True)
            raise InstallError(f"download of {destination.name} cancelled")
        try:
            req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
            with opener.open(req, timeout=REQUEST_TIMEOUT_SECONDS) as response, open(partial, "wb") as out:
                while True:
                    if cancel_event is not None and cancel_event.is_set():
                        raise InstallError(f"download of {destination.name} cancelled")
                    chunk = response.read(256 * 1024)
                    if not chunk:
                        break
                    out.write(chunk)
                # urllib asks for no compression, so Content-Length is the file's size unless a server encodes anyway
                encoded = response.headers.get("Content-Encoding", "identity").lower() != "identity"
                announced = None if encoded else response.headers.get("Content-Length")
            # urllib ends the read without an error when the connection drops early, so compare the length
            received = partial.stat().st_size
            if announced and announced.isdigit() and received != int(announced):
                raise InstallError(f"download of {destination.name} was cut short: got {received} of {announced} bytes")
            if policy_enabled("verify_sizes") and size and received != size:
                raise InstallError(f"size mismatch for {destination.name}: expected {size} bytes, got {received}")
            for algorithm, expected in (effective_hashes.items() if policy_enabled("verify_hashes") else ()):
                actual = file_hash(partial, algorithm)
                if actual.lower() != expected.lower():
                    raise InstallError(f"{algorithm} mismatch for {destination.name}: expected {expected}, got {actual}")
            partial.replace(destination)
            return
        except SecurityError:
            partial.unlink(missing_ok=True)
            raise
        except urllib.error.HTTPError as err:
            last_error = err
            if err.code not in RETRYABLE_STATUS:
                partial.unlink(missing_ok=True)
                raise InstallError(f"download of {destination.name} failed with HTTP {err.code}") from err
        except InstallError as err:
            if cancel_event is not None and cancel_event.is_set():
                partial.unlink(missing_ok=True)
                raise
            # a short file or a hash mismatch is usually a truncated transfer, retry it
            last_error = err
        except (urllib.error.URLError, TimeoutError, ConnectionError, OSError) as err:
            last_error = err
        partial.unlink(missing_ok=True)
        delay = 15 if isinstance(last_error, urllib.error.HTTPError) and last_error.code == 429 else 2**attempt
        log(f"download of {destination.name} failed ({last_error}), retrying in {delay}s ({attempt}/6)")
        if cancel_event is not None:
            if cancel_event.wait(delay):
                raise InstallError(f"download of {destination.name} cancelled")
        else:
            time.sleep(delay)
    raise InstallError(f"download of {destination.name} failed: {last_error}")


# ----------------------------------------------------------- path / FS safety


def safe_relative(path):
    """Validates a pack-provided relative path, returning a normalized PurePosixPath or None."""
    if not path or "\\" in path or "\x00" in path:
        return None
    rel = PurePosixPath(path)
    if rel.is_absolute() or not rel.parts or any(part in ("", ".", "..") for part in rel.parts):
        return None
    if ":" in rel.parts[0]:
        return None
    return rel


def is_internal_path(rel):
    """Returns True if `rel` targets an installer-managed internal path."""
    if not rel or not rel.parts:
        return False
    if any(part.lower().startswith(INTERNAL_PREFIX) for part in rel.parts):
        return True
    return rel.parts[0].lower() == MISSING_FILE.name.lower()


def ensure_tmp_isolated():
    """Returns a container-local ephemeral temp directory guaranteed to live outside ROOT."""
    global TMP
    root_resolved = ROOT.resolve()

    if TMP is not None:
        if TMP.is_symlink():
            raise SecurityError("temporary directory must not be a symlink")
        if TMP.resolve().is_relative_to(root_resolved):
            raise SecurityError("refusing temporary directory inside server root")
        TMP.mkdir(parents=True, exist_ok=True)
        return TMP

    if WORKDIR:
        candidate = Path(WORKDIR)
        if (
            candidate.is_dir()
            and not candidate.is_symlink()
            and not candidate.resolve().is_relative_to(root_resolved)
        ):
            work = candidate / "work"
            if work.is_symlink():
                raise SecurityError("temporary work directory must not be a symlink")
            work.mkdir(mode=0o700, parents=True, exist_ok=True)
            if work.resolve().is_relative_to(root_resolved):
                raise SecurityError("refusing temporary directory inside server root")
            TMP = work
            return TMP

    # Prefer /var/tmp (overlayfs with ample disk space) over /tmp (which Wings mounts as a small tmpfs).
    base_dir = None
    for candidate_base in ("/var/tmp", "/tmp"):
        p = Path(candidate_base)
        if p.is_dir() and os.access(p, os.W_OK) and not p.resolve().is_relative_to(root_resolved):
            base_dir = candidate_base
            break
    created = Path(tempfile.mkdtemp(prefix="modpack-installer-", dir=base_dir))
    os.chmod(created, 0o700)
    if created.resolve().is_relative_to(root_resolved):
        remove_path(created)
        raise SecurityError("refusing temporary directory inside server root")
    TMP = created
    return TMP


def cleanup_tmp(remove_workdir=False):
    """Removes the ephemeral temp workspace (and optional wrapper workdir) without following symlinks."""
    global TMP
    if TMP is not None:
        remove_path(TMP)
        TMP = None
    if remove_workdir and WORKDIR:
        candidate = Path(WORKDIR)
        try:
            root_resolved = ROOT.resolve()
            if not candidate.is_symlink() and candidate.is_dir() and not candidate.resolve().is_relative_to(root_resolved):
                remove_path(candidate)
        except OSError:
            pass


def validate_server_jarfile(value=None):
    """Validates SERVER_JARFILE so egg variables can never escape ROOT or hit internal paths."""
    raw = SERVER_JARFILE if value is None else value
    rel = safe_relative(raw)
    if rel is None or is_internal_path(rel):
        raise InstallError(f"unsafe SERVER_JARFILE: {raw!r}")
    return rel


def safe_dest(rel, allow_leaf_symlink=False):
    """Resolves `rel` under `ROOT`, rejecting symlink traversal on every ancestor (and leaf by default)."""
    if isinstance(rel, PurePosixPath):
        normalized = safe_relative(rel.as_posix())
    else:
        normalized = safe_relative(str(rel))
    if normalized is None:
        raise InstallError(f"unsafe destination path: {rel!r}")

    root_resolved = ROOT.resolve()
    current = ROOT
    parts = normalized.parts
    for index, part in enumerate(parts):
        current = current / part
        is_leaf = index == len(parts) - 1
        if current.is_symlink() and not (allow_leaf_symlink and is_leaf):
            raise InstallError(f"refusing to follow symlink at {normalized.as_posix()}")

    if allow_leaf_symlink and current.is_symlink():
        resolved = current.parent.resolve() / current.name
    else:
        resolved = current.resolve()
    if not resolved.is_relative_to(root_resolved):
        raise InstallError(f"destination escapes server root: {normalized.as_posix()}")
    return current


def remove_path(path):
    """Removes a file, symlink, or directory without ever following symlinks."""
    if path.is_symlink() or path.is_file():
        path.unlink(missing_ok=True)
    elif path.is_dir():
        shutil.rmtree(path, ignore_errors=True)


def atomic_write_text(rel, content):
    """Writes UTF-8 text atomically to `safe_dest(rel)` via a sibling temp file + os.replace()."""
    dest = safe_dest(rel)
    dest.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{dest.name}.", suffix=".tmp", dir=str(dest.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(content)
        os.replace(tmp_name, dest)
    except BaseException:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise
    return dest


def validate_zip_member_type(info):
    """Rejects symlink and special-file (FIFO/device/socket) entries inside ZIP archives."""
    mode = (info.external_attr >> 16) & 0o170000
    if mode == stat.S_IFLNK:
        raise SecurityError(f"archive contains a symlink entry: {info.filename!r}")
    if mode not in (0, stat.S_IFREG, stat.S_IFDIR):
        raise SecurityError(f"archive contains an unsupported special file entry: {info.filename!r}")


def read_zip_limited(archive, name, max_bytes=MAX_MANIFEST_BYTES):
    """Reads a zip member with an upper byte bound (defends against spoofed headers / zip bombs)."""
    info = archive.getinfo(name)
    validate_zip_member_type(info)
    if info.file_size > max_bytes:
        raise InstallError(f"{name} exceeds maximum allowed size ({max_bytes} bytes)")
    with archive.open(info) as source:
        data = source.read(max_bytes + 1)
    if len(data) > max_bytes:
        raise InstallError(f"{name} exceeds maximum allowed size ({max_bytes} bytes)")
    return data


def extract_member_limited(archive, info, destination, budget):
    """Extracts a single zip member while enforcing file-type, count, byte, and ratio budgets."""
    validate_zip_member_type(info)
    budget["files"] += 1
    if budget["files"] > MAX_EXTRACT_FILES:
        raise InstallError(f"archive exceeds maximum file count ({MAX_EXTRACT_FILES})")
    destination.parent.mkdir(parents=True, exist_ok=True)
    remove_path(destination)
    written = 0
    try:
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
        fd = os.open(destination, flags, 0o644)
        with archive.open(info) as source, os.fdopen(fd, "wb") as out:
            while True:
                chunk = source.read(256 * 1024)
                if not chunk:
                    break
                written += len(chunk)
                budget["bytes"] += len(chunk)
                if budget["bytes"] > MAX_EXTRACT_BYTES:
                    raise InstallError(f"archive exceeds maximum extracted size ({MAX_EXTRACT_BYTES} bytes)")
                if written > RATIO_CHECK_MIN_BYTES and info.compress_type != zipfile.ZIP_STORED:
                    if info.compress_size <= 0 or written > info.compress_size * MAX_DECOMPRESSION_RATIO:
                        raise SecurityError(
                            f"archive member {info.filename!r} exceeds maximum decompression ratio"
                        )
                out.write(chunk)
    except BaseException:
        remove_path(destination)
        raise


def minecraft_version_key(version):
    parts = []
    for piece in version.replace("-", ".").split("."):
        digits = "".join(ch for ch in piece if ch.isdigit())
        parts.append(int(digits) if digits else 0)
    return parts


def java_feature_version(minecraft_version):
    """Returns the Java feature release required by a Minecraft release."""
    key = minecraft_version_key(minecraft_version)
    if not key:
        return 21
    if key[0] >= 26:
        return 25
    if key[0] != 1:
        return 21
    minor = key[1] if len(key) > 1 else 0
    patch = key[2] if len(key) > 2 else 0
    if minor > 20 or (minor == 20 and patch >= 5):
        return 21
    if minor >= 17:
        return 17
    return 8


# ---------------------------------------------------------------- pack parsing


class PackFile:
    """A file that has to be downloaded into the server directory."""

    def __init__(self, target, urls, hashes, label, source=None, project_id=None, file_id=None):
        self.target = target  # PurePosixPath relative to the server root, or ("@datapacks", name)
        self.urls = urls
        self.hashes = hashes
        self.label = label
        # provenance written to the marker's "files" list
        self.source = source
        self.project_id = project_id
        self.file_id = file_id


MODRINTH_CDN_PATH = re.compile(r"^/data/([A-Za-z0-9]+)/versions/([A-Za-z0-9]+)/[^/]+$")


def modrinth_ids(urls):
    """Returns (project id, version id) parsed from a cdn.modrinth.com download URL, or (None, None)."""
    for url in urls:
        parsed = urllib.parse.urlsplit(url)
        if (parsed.hostname or "").lower() != "cdn.modrinth.com":
            continue
        match = MODRINTH_CDN_PATH.match(parsed.path)
        if match:
            return match.group(1), match.group(2)
    return None, None


def deduplicate_pack_files(files):
    """Deduplicates PackFile targets while preserving order (last entry wins)."""
    deduped = {}
    for item in files:
        key = item.target
        if key in deduped:
            del deduped[key]
        deduped[key] = item
    return list(deduped.values())


def parse_modrinth(archive):
    try:
        index = json.loads(read_zip_limited(archive, "modrinth.index.json"))
    except KeyError as err:
        raise InstallError("the modpack archive has no modrinth.index.json") from err
    if index.get("game") != "minecraft":
        raise InstallError(f"unsupported modpack game: {index.get('game')}")

    deps = index.get("dependencies") or {}
    minecraft = str(deps.get("minecraft") or "")
    loader = None
    for key, name in (("neoforge", "neoforge"), ("forge", "forge"), ("fabric-loader", "fabric"), ("quilt-loader", "quilt")):
        if deps.get(key):
            loader = (name, str(deps[key]))
            break

    files = []
    skipped = []
    for entry in index.get("files") or []:
        rel = safe_relative(entry.get("path") or "")
        if rel is None:
            raise SecurityError(f"modpack contains an unsafe path: {entry.get('path')!r}")
        if is_internal_path(rel):
            raise SecurityError(f"modpack contains a reserved internal path: {entry.get('path')!r}")
        if (entry.get("env") or {}).get("server") == "unsupported":
            skipped.append(str(rel))
            continue
        urls = [url for url in entry.get("downloads") or [] if host_allowed(url, MRPACK_HOSTS)]
        if not urls:
            raise InstallError(f"{rel} has no download from an allowed host")
        raw_hashes = entry.get("hashes") or {}
        verified = {
            alg: str(raw_hashes[alg]).strip().lower()
            for alg in ("sha512", "sha256", "sha1", "md5")
            if raw_hashes.get(alg) and str(raw_hashes[alg]).strip()
        }
        if policy_enabled("require_hashes") and not verified:
            raise InstallError(f"{rel} has no cryptographic hash in modrinth.index.json")
        project_id, version_id = modrinth_ids(urls)
        files.append(PackFile(rel, urls, verified, str(rel), "modrinth", project_id, version_id))

    return {
        "name": index.get("name") or PACK_NAME,
        "version": index.get("versionId") or VERSION_NAME,
        "minecraft": minecraft,
        "loader": loader,
        "files": deduplicate_pack_files(files),
        "missing": [],
        "client_skipped": skipped,
        "overrides": ["overrides", "server-overrides"],
    }


def load_resolved_curseforge():
    """Loads pre-resolved CurseForge file/mod metadata generated on the panel backend."""
    if not CF_RESOLVED_FILE:
        raise InstallError("CurseForge file metadata was not provided by the panel")
    resolved_path = Path(CF_RESOLVED_FILE)
    if resolved_path.is_symlink() or not resolved_path.is_file():
        raise SecurityError("pre-resolved CurseForge metadata file is missing or invalid")
    if resolved_path.resolve().is_relative_to(ROOT.resolve()):
        raise SecurityError("pre-resolved CurseForge metadata must not live inside server root")
    if resolved_path.stat().st_size > MAX_MANIFEST_BYTES:
        raise SecurityError("pre-resolved CurseForge metadata exceeds maximum allowed size")

    raw_b64 = resolved_path.read_text(encoding="utf-8")
    try:
        compressed = base64.b64decode("".join(raw_b64.split()), validate=True)
        with gzip.GzipFile(fileobj=io.BytesIO(compressed)) as gz:
            payload = gz.read(MAX_MANIFEST_BYTES + 1)
    except (ValueError, OSError) as err:
        raise InstallError(f"could not decode pre-resolved CurseForge metadata: {err}") from err
    if len(payload) > MAX_MANIFEST_BYTES:
        raise SecurityError("pre-resolved CurseForge metadata exceeds maximum decompressed size")

    try:
        data = json.loads(payload.decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as err:
        raise InstallError(f"could not parse pre-resolved CurseForge metadata: {err}") from err

    raw_files = data.get("files")
    raw_mods = data.get("mods")
    if not isinstance(raw_files, dict) or not isinstance(raw_mods, dict):
        raise InstallError("pre-resolved CurseForge metadata has invalid structure")

    cf_files = {}
    for key, value in raw_files.items():
        if isinstance(value, dict):
            cf_files[int(key)] = value
    cf_mods = {}
    for key, value in raw_mods.items():
        if isinstance(value, dict):
            cf_mods[int(key)] = value
    return cf_files, cf_mods


def chunks(items, size):
    for start in range(0, len(items), size):
        yield items[start : start + size]


def modrinth_copies(sha1_hashes):
    """Looks up files on Modrinth by SHA-1 so CurseForge files that block third-party downloads can still be fetched."""
    found = {}
    for batch in chunks(sorted(sha1_hashes), 500):
        try:
            versions = post_json(f"{MODRINTH_API}/version_files", {"hashes": batch, "algorithm": "sha1"})
        except InstallError as err:
            log(f"Modrinth lookup failed: {err}")
            continue
        for sha1, version in versions.items():
            for file in version.get("files") or []:
                if (file.get("hashes") or {}).get("sha1", "").lower() == sha1.lower() and host_allowed(
                    file.get("url", ""), MRPACK_HOSTS
                ):
                    found[sha1.lower()] = file["url"]
    return found


def curseforge_hashes_of(file):
    """Extracts SHA-1 (algo=1) and/or MD5 (algo=2) hashes from a CurseForge file record."""
    hashes = {}
    for item in file.get("hashes") or []:
        val = str(item.get("value") or "").strip().lower()
        if not val:
            continue
        if item.get("algo") == 1:
            hashes["sha1"] = val
        elif item.get("algo") == 2:
            hashes["md5"] = val
    return hashes


def parse_curseforge(archive):
    try:
        manifest = json.loads(read_zip_limited(archive, "manifest.json"))
    except KeyError as err:
        raise InstallError("the modpack archive has no manifest.json") from err

    minecraft_info = manifest.get("minecraft") or {}
    minecraft = str(minecraft_info.get("version") or "")
    loaders = sorted(minecraft_info.get("modLoaders") or [], key=lambda item: not item.get("primary"))
    loader = None
    if loaders:
        loader_id = str(loaders[0].get("id") or "")
        name, _, version = loader_id.partition("-")
        name = name.lower()
        if name in ("forge", "neoforge", "fabric", "quilt") and version:
            loader = (name, version)

    entries = [entry for entry in manifest.get("files") or [] if entry.get("required", True)]
    if entries:
        cf_files, cf_mods = load_resolved_curseforge()
        log(f"loaded {len(cf_files)} pre-resolved CurseForge files from panel")
    else:
        cf_files, cf_mods = {}, {}

    # First pass: validate filenames and filter out skipped files so we never look up
    # skipped client-only files or resource/shader packs on Modrinth.
    kept = []
    skipped = []
    blocked_sha1s = set()
    for entry in entries:
        file_id = int(entry["fileID"])
        project_id = int(entry["projectID"])
        file = cf_files.get(file_id)
        mod = cf_mods.get(project_id) or {}
        mod_name = mod.get("name") or f"project {project_id}"
        if file is None:
            raise InstallError(f"CurseForge file {file_id} of {mod_name} could not be resolved")
        file_mod_id = file.get("modId")
        if file_mod_id is not None and int(file_mod_id) != project_id:
            raise SecurityError(
                f"CurseForge file {file_id} does not match project {project_id}"
            )

        filename = str(file.get("fileName") or "")
        rel_name = safe_relative(filename)
        if rel_name is None or "/" in filename or is_internal_path(rel_name):
            raise SecurityError(f"CurseForge file {file_id} has an unsafe name: {filename!r}")

        class_id = mod.get("classId") or CF_CLASS_MODS
        game_versions = {str(v).lower() for v in file.get("gameVersions") or []}
        if class_id in (CF_CLASS_RESOURCE_PACKS, CF_CLASS_SHADERS, CF_CLASS_WORLDS):
            skipped.append(filename)
            continue
        if "client" in game_versions and "server" not in game_versions:
            skipped.append(filename)
            continue

        hashes = curseforge_hashes_of(file)
        if not file.get("downloadUrl") and hashes.get("sha1"):
            blocked_sha1s.add(hashes["sha1"])
        kept.append((entry, file, mod, mod_name, filename, class_id, hashes))

    fallbacks = modrinth_copies(blocked_sha1s) if blocked_sha1s else {}

    files = []
    missing = []
    for entry, file, mod, mod_name, filename, class_id, hashes in kept:
        if class_id == CF_CLASS_DATAPACKS:
            target = ("@datapacks", filename)
        else:
            target = PurePosixPath("mods") / filename

        sha1 = hashes.get("sha1", "")
        url = file.get("downloadUrl")
        if url and not host_allowed(url, CURSEFORGE_HOSTS):
            raise InstallError(f"{filename} has a download URL on an unexpected host: {host_of(url)}")
        if not url and sha1 and sha1 in fallbacks:
            log(f"{filename} blocks third-party downloads on CurseForge, using the identical Modrinth copy")
            url = fallbacks[sha1]
        if not url:
            slug = mod.get("slug") or entry["projectID"]
            section = "data-packs" if class_id == CF_CLASS_DATAPACKS else "mc-mods"
            raw_fp = file.get("fileFingerprint")
            fingerprint = (
                raw_fp
                if isinstance(raw_fp, int) and not isinstance(raw_fp, bool) and raw_fp >= 0
                else None
            )
            missing.append(
                {
                    "name": mod_name,
                    "file": filename,
                    "project_id": int(entry["projectID"]),
                    "file_id": int(entry["fileID"]),
                    "target": str(target[1] if isinstance(target, tuple) else target),
                    "url": f"https://www.curseforge.com/minecraft/{section}/{slug}/files/{entry['fileID']}",
                    "sha1": sha1 or None,
                    "fingerprint": fingerprint,
                }
            )
            continue
        if policy_enabled("require_hashes") and not hashes:
            raise InstallError(f"{filename} has no cryptographic hash from CurseForge")
        files.append(
            PackFile(target, [url], hashes, filename, "curseforge", str(entry["projectID"]), str(entry["fileID"]))
        )

    raw_overrides = manifest.get("overrides")
    if raw_overrides is None or str(raw_overrides).strip() == "":
        overrides_list = ["overrides"]
    else:
        normalized_override = str(raw_overrides).strip().strip("/")
        overrides_list = [normalized_override]

    return {
        "name": manifest.get("name") or PACK_NAME,
        "version": manifest.get("version") or VERSION_NAME,
        "minecraft": minecraft,
        "loader": loader,
        "files": deduplicate_pack_files(files),
        "missing": missing,
        "client_skipped": skipped,
        "overrides": overrides_list,
    }


def parse_uploaded_archive(archive):
    """Auto-detects and parses an uploaded Modrinth (.mrpack) or CurseForge (.zip) archive."""
    names = set(archive.namelist())
    if "modrinth.index.json" in names:
        return parse_modrinth(archive)
    if "manifest.json" in names:
        return parse_curseforge(archive)
    raise InstallError("uploaded archive is neither a Modrinth (.mrpack) nor a CurseForge (.zip) modpack")


# ------------------------------------------------------------------- staging


def stage_path(target):
    tmp = ensure_tmp_isolated()
    if isinstance(target, tuple):
        return tmp / "files" / "@datapacks" / target[1]
    return tmp / "files" / target


def stage_files(files):
    files = deduplicate_pack_files(files)
    total = len(files)
    if total == 0:
        return
    done = 0
    cancel_event = threading.Event()
    allowed_hosts = tuple(dict.fromkeys(MRPACK_DOWNLOAD_HOSTS + CURSEFORGE_HOSTS))

    def fetch(item):
        last = None
        for url in item.urls:
            if cancel_event.is_set():
                raise InstallError(f"download of {item.label} cancelled")
            try:
                download(
                    url,
                    stage_path(item.target),
                    item.hashes,
                    allowed_hosts=allowed_hosts,
                    require_hash=True,
                    cancel_event=cancel_event,
                )
                return item
            except SecurityError:
                cancel_event.set()
                raise
            except InstallError as err:
                last = err
        cancel_event.set()
        raise last

    with concurrent.futures.ThreadPoolExecutor(max_workers=WORKERS) as pool:
        futures = [pool.submit(fetch, item) for item in files]
        try:
            for future in concurrent.futures.as_completed(futures):
                item = future.result()
                done += 1
                log(f"downloaded {done}/{total}: {item.label}")
                progress(10 + done * 60 / total, f"Downloading files ({done}/{total})")
        except BaseException:
            cancel_event.set()
            for future in futures:
                future.cancel()
            raise


def level_name():
    try:
        properties = safe_dest("server.properties")
    except InstallError:
        return "world"
    if properties.is_file():
        for line in properties.read_text(encoding="utf-8", errors="replace").splitlines():
            key, sep, value = line.partition("=")
            if sep and key.strip() == "level-name" and value.strip():
                rel = safe_relative(value.strip())
                if rel is not None:
                    return str(rel)
    return "world"


def protected_names():
    """Top-level server-operator paths, including dynamic level-name and its Nether/End dimensions."""
    level = level_name()
    top = PurePosixPath(level).parts[0]
    return PROTECTED | {top, f"{top}_nether", f"{top}_the_end"}


def should_skip_target(rel, protected, decided):
    """Returns True if `rel` is a client-only entry or a pre-existing protected path."""
    top = rel.parts[0]
    if top.lower() in CLIENT_OVERRIDES:
        return True
    if top in protected:
        if top not in decided:
            existing = ROOT / top
            decided[top] = not (existing.exists() or existing.is_symlink())
            if not decided[top]:
                log(f"keeping the existing {top} (not overwritten by the modpack)")
        if not decided[top]:
            return True
    return False


def is_config_path(rel):
    """Returns True if `rel` is a file placed under `config/` or `defaultconfigs/`."""
    return bool(rel.parts) and rel.parts[0] in CONFIG_DIRS


def modpack_new_rel(rel):
    """Returns `<rel>.modpack-new` for writing a new pack's config beside a user-edited one."""
    return rel.with_name(rel.name + MODPACK_NEW_SUFFIX)


def detect_user_edited_configs(previous):
    """Hashes previously managed configs on disk and returns (edited_paths, valid_previous_hashes)."""
    edited = set()
    valid_hashes = {}
    if not isinstance(previous, dict):
        return edited, valid_hashes
    raw_hashes = previous.get("managed_config_hashes")
    if not isinstance(raw_hashes, dict):
        return edited, valid_hashes
    for rel_str, expected_sha256 in raw_hashes.items():
        if not isinstance(expected_sha256, str) or not expected_sha256.strip():
            continue
        rel = safe_relative(str(rel_str))
        if rel is None or not is_config_path(rel):
            continue
        norm_rel = rel.as_posix()
        norm_hash = expected_sha256.strip().lower()
        valid_hashes[norm_rel] = norm_hash
        try:
            disk = safe_dest(rel)
        except InstallError:
            continue
        if disk.is_file():
            actual = file_hash(disk, "sha256").lower()
            if actual != norm_hash:
                edited.add(norm_rel)
    return edited, valid_hashes


def move_staged(
    protected_decided=None,
    user_edited_configs=None,
    config_hashes=None,
    preserved_configs=None,
):
    """Moves staged pack files into ROOT, enforcing PROTECTED, CLIENT_OVERRIDES, config preservation, and safe_dest().

    Returns the list of POSIX relative paths of datapacks placed under <level>/datapacks/.
    """
    tmp = ensure_tmp_isolated()
    staged_root = tmp / "files"
    if not staged_root.exists():
        return []
    decided = {} if protected_decided is None else protected_decided
    protected = protected_names()
    edited = user_edited_configs or set()
    datapacks_placed = []

    datapacks = staged_root / "@datapacks"
    if datapacks.exists():
        world_rel = safe_relative(level_name()) or PurePosixPath("world")
        datapacks_rel = world_rel / "datapacks"
        target_dir = safe_dest(datapacks_rel)
        target_dir.mkdir(parents=True, exist_ok=True)
        for item in sorted(datapacks.iterdir()):
            if item.is_dir():
                continue
            item_rel = datapacks_rel / item.name
            dest = safe_dest(item_rel)
            remove_path(dest)
            shutil.move(str(item), str(dest))
            datapacks_placed.append(item_rel.as_posix())
        remove_path(datapacks)

    for path in sorted(staged_root.rglob("*")):
        if path.is_dir():
            continue
        rel = safe_relative(path.relative_to(staged_root).as_posix())
        if rel is None:
            raise SecurityError(f"staged file has an unsafe path: {path.name!r}")
        if is_internal_path(rel):
            raise SecurityError(f"staged file targets reserved internal path: {rel.as_posix()!r}")
        if should_skip_target(rel, protected, decided):
            remove_path(path)
            continue
        rel_str = rel.as_posix()
        if is_config_path(rel) and rel_str in edited:
            new_rel = modpack_new_rel(rel)
            destination = safe_dest(new_rel)
            destination.parent.mkdir(parents=True, exist_ok=True)
            remove_path(destination)
            shutil.move(str(path), str(destination))
            log(f"keeping user-edited config {rel_str}; new pack default saved to {new_rel.as_posix()}")
            if preserved_configs is not None:
                preserved_configs.add(rel_str)
            if config_hashes is not None:
                config_hashes[rel_str] = file_hash(destination, "sha256")
            continue
        destination = safe_dest(rel)
        destination.parent.mkdir(parents=True, exist_ok=True)
        remove_path(destination)
        shutil.move(str(path), str(destination))
        if is_config_path(rel) and config_hashes is not None:
            config_hashes[rel_str] = file_hash(destination, "sha256")
    return datapacks_placed


def apply_overrides(
    archive,
    prefixes,
    placed=None,
    protected_decided=None,
    user_edited_configs=None,
    config_hashes=None,
    preserved_configs=None,
):
    """Extracts the override folders of the pack. Returns the top-level names it wrote.

    Every written path (POSIX, relative to the server root) is added to `placed` when given.
    """
    written = set()
    decided = {} if protected_decided is None else protected_decided
    protected = protected_names()
    edited = user_edited_configs or set()
    budget = {"files": 0, "bytes": 0}

    for prefix in prefixes:
        clean = prefix.strip().strip("/")
        if clean:
            prefix_rel = safe_relative(clean)
            if prefix_rel is None or is_internal_path(prefix_rel):
                raise SecurityError(f"modpack has an unsafe overrides prefix: {prefix!r}")
            base = clean + "/"
        else:
            base = ""

        for info in archive.infolist():
            if base:
                if not info.filename.startswith(base):
                    continue
                inner = info.filename[len(base) :]
            else:
                inner = info.filename
                if inner in PACK_META_FILES:
                    continue
            validate_zip_member_type(info)
            if info.is_dir():
                dir_inner = inner.rstrip("/")
                if dir_inner:
                    dir_rel = safe_relative(dir_inner)
                    if dir_rel is None:
                        raise SecurityError(f"modpack override has an unsafe path: {info.filename!r}")
                    if is_internal_path(dir_rel):
                        raise SecurityError(f"modpack override targets reserved internal path: {info.filename!r}")
                continue
            rel = safe_relative(inner)
            if rel is None:
                raise SecurityError(f"modpack override has an unsafe path: {info.filename!r}")
            if is_internal_path(rel):
                raise SecurityError(f"modpack override targets reserved internal path: {info.filename!r}")
            if should_skip_target(rel, protected, decided):
                continue
            rel_str = rel.as_posix()
            if is_config_path(rel) and rel_str in edited:
                new_rel = modpack_new_rel(rel)
                destination = safe_dest(new_rel)
                extract_member_limited(archive, info, destination, budget)
                log(f"keeping user-edited config {rel_str}; new pack default saved to {new_rel.as_posix()}")
                written.add(rel.parts[0])
                if preserved_configs is not None:
                    preserved_configs.add(rel_str)
                if config_hashes is not None:
                    config_hashes[rel_str] = file_hash(destination, "sha256")
                continue
            destination = safe_dest(rel)
            extract_member_limited(archive, info, destination, budget)
            written.add(rel.parts[0])
            if placed is not None:
                placed.add(rel_str)
            if is_config_path(rel) and config_hashes is not None:
                config_hashes[rel_str] = file_hash(destination, "sha256")
    return sorted(written)


def tracked_mod_files(pack_files, override_paths):
    """Builds the marker's "files" list: every file the pack placed under mods/ that is still on disk."""
    entries = {}
    for item in pack_files:
        if isinstance(item.target, tuple):
            continue
        path = item.target.as_posix()
        entries[path] = (item.source, item.project_id, item.file_id)
    for path in override_paths:
        entries[path] = ("override", None, None)  # overrides are extracted after downloads and win
    files = []
    for path in sorted(entries):
        rel = safe_relative(path)
        if rel is None or rel.parts[0] != "mods":
            continue
        disk = safe_dest(rel)
        if not disk.is_file():
            continue  # removed as client-only
        source, project_id, file_id = entries[path]
        files.append(
            {"path": path, "sha1": file_hash(disk, "sha1"), "source": source, "project_id": project_id, "file_id": file_id}
        )
    return files


def wipe_server_root():
    """Deletes every entry in ROOT without following symlinks (TMP lives outside ROOT)."""
    for entry in list(ROOT.iterdir()):
        remove_path(entry)


def remove_previous_install(previous):
    """Removes the mods, datapacks, scripts and mod loader of the previous installation (replace mode)."""
    remove_path(safe_dest("mods", allow_leaf_symlink=True))
    if previous:
        for name in REPLACEABLE_SCRIPT_DIRS:
            if name in (previous.get("managed") or []):
                remove_path(safe_dest(name, allow_leaf_symlink=True))
        for dp in previous.get("datapacks") or []:
            rel = safe_relative(str(dp))
            if rel is not None:
                try:
                    remove_path(safe_dest(rel, allow_leaf_symlink=True))
                except InstallError:
                    pass
    jar_rel = validate_server_jarfile(SERVER_JARFILE)
    for name in (
        "libraries",
        ".fabric",
        ".quilt",
        ".mcvc-type.json",
        "versions",
        "run.sh",
        "run.bat",
        "unix_args.txt",
        "fabric-server-launch.jar",
        "fabric-server-launcher.properties",
        "quilt-server-launch.jar",
        "quilt-server-launcher.properties",
        jar_rel.as_posix(),
    ):
        rel = safe_relative(name)
        if rel is not None:
            remove_path(safe_dest(rel, allow_leaf_symlink=True))
    for pattern in ("forge-*.jar", "neoforge-*.jar", "minecraft_server*.jar", "fabric-server-mc.*.jar"):
        for path in ROOT.glob(pattern):
            if path.parent == ROOT:
                remove_path(path)


# ------------------------------------------------------------ loader install


def mcjars_build(kind, minecraft, version):
    try:
        url = f"{MCJARS_API}/builds/{urllib.parse.quote(kind, safe='')}/{urllib.parse.quote(minecraft, safe='')}"
        builds = get_json(url).get("builds") or []
    except InstallError as err:
        log(f"mcjars lookup failed: {err}")
        return None, []
    wanted = {version, version.removeprefix(f"{minecraft}-"), f"{minecraft}-{version}"}
    for build in builds:
        if str(build.get("projectVersionId")) in wanted or str(build.get("name")) in wanted:
            return build, builds
    return None, builds


def resolve_mcjars_location(raw_location):
    """Normalizes an mcjars unzip location without using str.strip('./')."""
    loc = str("." if raw_location is None else raw_location).strip()
    if loc in ("", ".", "./"):
        return PurePosixPath(".")
    while loc.startswith("./"):
        loc = loc[2:]
    loc = loc.rstrip("/")
    if loc in ("", "."):
        return PurePosixPath(".")
    rel = safe_relative(loc)
    if rel is None:
        raise InstallError(f"mcjars returned an unsafe installation path: {raw_location!r}")
    return rel


def normalize_zip_member(filename):
    """Normalizes a zip member path, returning None to skip root entries or raising InstallError if unsafe."""
    name = filename.rstrip("/")
    if name in ("", "."):
        return None
    while name.startswith("./"):
        name = name[2:]
    if name in ("", "."):
        return None
    rel = safe_relative(name)
    if rel is None:
        raise InstallError(f"loader archive has an unsafe path: {filename!r}")
    return rel


def stage_mcjars_downloads(build, stage_dir):
    """Downloads all mcjars 'download' steps into `stage_dir` after validating URLs and paths."""
    staged = {}
    for step_group in build.get("installation") or []:
        for step in step_group:
            if step.get("type") != "download":
                continue
            rel = safe_relative(str(step.get("file") or ""))
            if rel is None:
                raise InstallError("mcjars returned an unsafe installation path")
            step_url = str(step.get("url") or "")
            validate_url(step_url, allowed_hosts=LOADER_HOSTS, resolve_dns=False)
            log(f"downloading {rel}")
            size = step.get("size")
            dest = stage_dir / rel
            download(
                step_url,
                dest,
                size=size if isinstance(size, int) and size > 0 else None,
                allowed_hosts=LOADER_HOSTS,
            )
            staged[rel.as_posix()] = dest
    return staged


def run_mcjars_installation(build, staged_downloads=None):
    budget = {"files": 0, "bytes": 0}
    for step_group in build.get("installation") or []:
        for step in step_group:
            kind = step.get("type")
            if kind == "download":
                rel = safe_relative(str(step.get("file") or ""))
                if rel is None:
                    raise InstallError("mcjars returned an unsafe installation path")
                dest = safe_dest(rel)
                dest.parent.mkdir(parents=True, exist_ok=True)
                if staged_downloads and rel.as_posix() in staged_downloads and staged_downloads[rel.as_posix()].is_file():
                    remove_path(dest)
                    shutil.move(str(staged_downloads[rel.as_posix()]), str(dest))
                else:
                    step_url = str(step.get("url") or "")
                    validate_url(step_url, allowed_hosts=LOADER_HOSTS, resolve_dns=False)
                    log(f"downloading {rel}")
                    size = step.get("size")
                    download(
                        step_url,
                        dest,
                        size=size if isinstance(size, int) and size > 0 else None,
                        allowed_hosts=LOADER_HOSTS,
                    )
            elif kind == "unzip":
                rel = safe_relative(str(step.get("file") or ""))
                if rel is None:
                    raise InstallError("mcjars returned an unsafe installation path")
                loc_rel = resolve_mcjars_location(step.get("location"))
                zip_src = safe_dest(rel)
                with zipfile.ZipFile(zip_src) as archive:
                    for info in archive.infolist():
                        validate_zip_member_type(info)
                        member = normalize_zip_member(info.filename)
                        if member is None:
                            continue
                        target_rel = member if loc_rel == PurePosixPath(".") else loc_rel / member
                        if is_internal_path(target_rel):
                            raise SecurityError(f"loader archive targets reserved internal path: {info.filename!r}")
                        destination = safe_dest(target_rel)
                        if info.is_dir():
                            destination.mkdir(parents=True, exist_ok=True)
                            continue
                        extract_member_limited(archive, info, destination, budget)
            elif kind == "remove":
                rel = safe_relative(str(step.get("location") or ""))
                if rel is None:
                    raise InstallError("mcjars returned an unsafe installation path")
                remove_path(safe_dest(rel, allow_leaf_symlink=True))
            else:
                raise InstallError(f"unsupported mcjars installation step: {kind}")


def ensure_java(minecraft):
    tmp = ensure_tmp_isolated()
    feature = java_feature_version(minecraft)
    java_home = tmp / f"jre-{feature}"
    java = java_home / "bin" / "java"
    if java.is_file() and not java.is_symlink() and java.resolve().is_relative_to(java_home.resolve()):
        return java
    arch = {"x86_64": "x64", "amd64": "x64", "aarch64": "aarch64", "arm64": "aarch64"}.get(
        platform.machine().lower(), "x64"
    )
    url = f"https://api.adoptium.net/v3/binary/latest/{feature}/ga/linux/{arch}/jre/hotspot/normal/eclipse"
    archive_path = tmp / f"jre-{feature}.tar.gz"
    log(f"downloading a Java {feature} runtime to run the loader installer")
    download(url, archive_path, allowed_hosts=ADOPTIUM_HOSTS)
    extract_to = tmp / f"jre-{feature}-extract"
    remove_path(extract_to)
    with tarfile.open(archive_path) as archive:
        archive.extractall(extract_to, filter="data")
    entries = list(extract_to.iterdir())
    if not entries:
        raise InstallError("downloaded Java runtime archive was empty")
    entries[0].rename(java_home)
    remove_path(extract_to)
    archive_path.unlink(missing_ok=True)
    if not java.is_file() or java.is_symlink() or not java.resolve().is_relative_to(java_home.resolve()):
        raise SecurityError("downloaded Java runtime did not produce a valid container-local binary")
    return java


def sanitized_subprocess_env(java_path):
    """Builds a minimal environment without secrets for invoking Java loader installers."""
    tmp = ensure_tmp_isolated()
    java_user_home = tmp / "java-home"
    java_user_home.mkdir(parents=True, exist_ok=True)
    return {
        "PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        "HOME": str(java_user_home),
        "JAVA_HOME": str(java_path.parent.parent),
        "LANG": os.environ.get("LANG", "C.UTF-8"),
    }


def official_installer_url(loader, version, minecraft):
    if loader == "forge":
        full = version if version.startswith(f"{minecraft}-") else f"{minecraft}-{version}"
        q_full = urllib.parse.quote(full, safe="")
        return f"https://maven.minecraftforge.net/net/minecraftforge/forge/{q_full}/forge-{q_full}-installer.jar"
    if minecraft == "1.20.1":
        full = version if version.startswith("1.20.1-") else f"1.20.1-{version}"
        q_full = urllib.parse.quote(full, safe="")
        return f"https://maven.neoforged.net/releases/net/neoforged/forge/{q_full}/forge-{q_full}-installer.jar"
    q_ver = urllib.parse.quote(version, safe="")
    return f"https://maven.neoforged.net/releases/net/neoforged/neoforge/{q_ver}/neoforge-{q_ver}-installer.jar"


def place_forge_server_jar():
    """Places Forge launcher jar at SERVER_JARFILE, preserving forge-*-shim.jar for interop."""
    jar_rel = validate_server_jarfile(SERVER_JARFILE)
    jars = [
        p
        for p in ROOT.glob("forge-*.jar")
        if p.parent == ROOT and not p.is_symlink() and "installer" not in p.name
    ]
    if not jars:
        return
    # Prefer Forge 1.20.3+ shim jar, then classic non-universal/universal jars.
    jars.sort(key=lambda p: (not p.name.endswith("-shim.jar"), "universal" in p.name, p.name))
    chosen = jars[0]
    target = safe_dest(jar_rel)
    if chosen.resolve() == target.resolve():
        return
    target.parent.mkdir(parents=True, exist_ok=True)
    remove_path(target)
    if chosen.name.endswith("-shim.jar"):
        # Keep forge-*-shim.jar intact so run.sh and MC-Mod-Installer's forge_shim() keep working.
        shutil.copyfile(chosen, target)
    else:
        chosen.rename(target)


def run_official_installer(loader, version, minecraft, installer=None, java=None):
    tmp = ensure_tmp_isolated()
    if java is None:
        java = ensure_java(minecraft)
    if installer is None:
        url = official_installer_url(loader, version, minecraft)
        installer = tmp / "loader-installer.jar"
        log(f"downloading the official {loader} {version} installer")
        download(url, installer, allowed_hosts=LOADER_HOSTS)

    root_resolved = ROOT.resolve()
    tmp_resolved = tmp.resolve()
    java_path = Path(java)
    installer_path = Path(installer)
    if (
        java_path.is_symlink()
        or not java_path.is_file()
        or not java_path.resolve().is_relative_to(tmp_resolved)
        or java_path.resolve().is_relative_to(root_resolved)
    ):
        raise SecurityError("refusing to execute Java binary outside isolated temp directory")
    if (
        installer_path.is_symlink()
        or not installer_path.is_file()
        or not installer_path.resolve().is_relative_to(tmp_resolved)
        or installer_path.resolve().is_relative_to(root_resolved)
    ):
        raise SecurityError("refusing to execute loader installer outside isolated temp directory")

    log(f"running the {loader} installer, this can take a few minutes")
    try:
        result = subprocess.run(
            [str(java_path), "-jar", str(installer_path), "--installServer", str(ROOT)],
            cwd=str(ROOT),
            env=sanitized_subprocess_env(java_path),
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=INSTALLER_TIMEOUT_SECONDS,
        )
    except subprocess.TimeoutExpired as err:
        raise InstallError(f"the {loader} installer timed out after {INSTALLER_TIMEOUT_SECONDS}s") from err
    for line in result.stdout.splitlines()[-25:]:
        log(f"  {line}")
    if result.returncode != 0:
        raise InstallError(f"the {loader} installer exited with code {result.returncode}")
    for leftover in ROOT.glob("*installer.jar.log"):
        if leftover.parent == ROOT:
            remove_path(leftover)

    if expose_unix_args():
        log("installed a modern Forge/NeoForge server; the startup command must use @unix_args.txt")
        return
    place_forge_server_jar()


def expose_unix_args():
    """Modern Forge/NeoForge start through @unix_args.txt; copies it to the server root like the stock Forge eggs
    do, so `@unix_args.txt` startups work. Returns whether the installed loader has one."""
    root_resolved = ROOT.resolve()
    args = []
    for candidate in sorted(ROOT.glob("libraries/net/*/*/*/unix_args.txt")):
        rel = safe_relative(candidate.relative_to(ROOT).as_posix())
        if rel is None:
            continue
        try:
            checked = safe_dest(rel)
        except InstallError:
            continue
        if checked.is_file() and checked.resolve().is_relative_to(root_resolved):
            args.append(checked)
    if not args:
        return False
    dest = safe_dest("unix_args.txt")
    dest.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=".unix_args.txt.", suffix=".tmp", dir=str(dest.parent))
    try:
        os.close(fd)
        shutil.copyfile(args[-1], tmp_name)
        os.replace(tmp_name, dest)
    except BaseException:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise
    return True


def fabric_meta_launcher(minecraft, version, destination=None):
    installers = get_json("https://meta.fabricmc.net/v2/versions/installer")
    if not installers:
        raise InstallError("meta.fabricmc.net returned no installer versions")
    stable = next((item for item in installers if item.get("stable")), installers[0])
    installer_version = str(stable.get("version") or "")
    if not installer_version:
        raise InstallError("meta.fabricmc.net returned an invalid installer version")
    url = (
        "https://meta.fabricmc.net/v2/versions/loader/"
        f"{urllib.parse.quote(minecraft, safe='')}/"
        f"{urllib.parse.quote(version, safe='')}/"
        f"{urllib.parse.quote(installer_version, safe='')}/server/jar"
    )
    target = destination if destination is not None else safe_dest(validate_server_jarfile(SERVER_JARFILE))
    download(url, target, allowed_hosts=LOADER_HOSTS)


def pick_fallback_build(builds):
    """Picks the first non-experimental build, falling back to the first available experimental build."""
    return next((b for b in builds if not b.get("experimental")), builds[0] if builds else None)


def prepare_loader(loader, version, minecraft):
    """Resolves and stages all loader artifacts in container-local TMP before touching existing server files."""
    if not minecraft:
        raise InstallError("the modpack does not declare a Minecraft version")
    tmp = ensure_tmp_isolated()
    kind = {"fabric": "FABRIC", "quilt": "QUILT", "forge": "FORGE", "neoforge": "NEOFORGE"}[loader]
    stage_dir = tmp / "loader"
    stage_dir.mkdir(parents=True, exist_ok=True)
    build, builds = mcjars_build(kind, minecraft, version)
    if build:
        log(f"staging {loader} {version} for Minecraft {minecraft}")
        staged = stage_mcjars_downloads(build, stage_dir)
        return {"strategy": "mcjars", "loader": loader, "build": build, "staged": staged}
    if loader == "fabric":
        log(f"staging fabric {version} for Minecraft {minecraft} from meta.fabricmc.net")
        staged_jar = stage_dir / "fabric-server.jar"
        fabric_meta_launcher(minecraft, version, destination=staged_jar)
        return {"strategy": "fabric_meta", "loader": loader, "jar": staged_jar}
    if loader in ("forge", "neoforge"):
        try:
            url = official_installer_url(loader, version, minecraft)
            installer = stage_dir / "loader-installer.jar"
            log(f"downloading the official {loader} {version} installer")
            download(url, installer, allowed_hosts=LOADER_HOSTS)
            java = ensure_java(minecraft)
            return {
                "strategy": "official",
                "loader": loader,
                "version": version,
                "minecraft": minecraft,
                "installer": installer,
                "java": java,
                "builds": builds,
            }
        except InstallError as err:
            fallback = pick_fallback_build(builds)
            if not fallback:
                raise
            log(f"{err}; falling back to {loader} {fallback.get('name')}")
            staged = stage_mcjars_downloads(fallback, stage_dir)
            return {"strategy": "mcjars", "loader": loader, "build": fallback, "staged": staged}
    fallback = pick_fallback_build(builds)
    if not fallback:
        raise InstallError(f"no {loader} build is available for Minecraft {minecraft}")
    log(f"{loader} {version} is unavailable, staging {fallback.get('name')} instead")
    staged = stage_mcjars_downloads(fallback, stage_dir)
    return {"strategy": "mcjars", "loader": loader, "build": fallback, "staged": staged}


def apply_loader(plan):
    """Applies a prepared loader plan onto ROOT."""
    loader = plan["loader"]
    strategy = plan["strategy"]
    jar_rel = validate_server_jarfile(SERVER_JARFILE)

    if strategy == "mcjars":
        run_mcjars_installation(plan["build"], staged_downloads=plan.get("staged"))
    elif strategy == "fabric_meta":
        target = safe_dest(jar_rel)
        target.parent.mkdir(parents=True, exist_ok=True)
        remove_path(target)
        shutil.move(str(plan["jar"]), str(target))
    elif strategy == "official":
        try:
            run_official_installer(
                loader,
                plan["version"],
                plan["minecraft"],
                installer=plan["installer"],
                java=plan["java"],
            )
        except InstallError as err:
            fallback = pick_fallback_build(plan.get("builds") or [])
            if not fallback:
                raise
            log(f"{err}; falling back to {loader} {fallback.get('name')}")
            run_mcjars_installation(fallback)
    else:
        raise InstallError(f"unknown loader plan strategy: {strategy!r}")

    # mcjars builds start with `java -jar server.jar`; Forge/NeoForge eggs start with `@unix_args.txt`, so offer both
    if loader in ("forge", "neoforge"):
        if not expose_unix_args():
            target = safe_dest(jar_rel)
            if not target.exists():
                place_forge_server_jar()

    produced = ROOT / "server.jar"
    if jar_rel.as_posix() != "server.jar" and produced.exists() and not produced.is_symlink():
        target = safe_dest(jar_rel)
        target.parent.mkdir(parents=True, exist_ok=True)
        remove_path(target)
        produced.rename(target)


def install_loader(loader, version, minecraft):
    """Stages and applies a mod loader (convenience wrapper)."""
    plan = prepare_loader(loader, version, minecraft)
    apply_loader(plan)


# ------------------------------------------------------- client-only cleanup


def table_list(value):
    """A TOML array of tables (or one table) as a list of tables; anything else in a malformed file as empty."""
    if isinstance(value, dict):
        return [value]
    return [item for item in value if isinstance(item, dict)] if isinstance(value, list) else []


def read_mod_metadata(jar):
    """Returns (mod ids, client_only, required dependency ids) of a mod jar."""
    ids, required = set(), set()
    client_only = False
    try:
        with zipfile.ZipFile(jar) as archive:
            names = set(archive.namelist())
            if "fabric.mod.json" in names:
                data = json.loads(
                    read_zip_limited(archive, "fabric.mod.json", MAX_MOD_METADATA_BYTES).decode("utf-8", errors="replace"),
                    strict=False,
                )
                if data.get("id"):
                    ids.add(str(data["id"]).lower())
                client_only = client_only or data.get("environment") == "client"
                required.update(str(key).lower() for key in (data.get("depends") or {}))
            if "quilt.mod.json" in names:
                data = json.loads(
                    read_zip_limited(archive, "quilt.mod.json", MAX_MOD_METADATA_BYTES).decode("utf-8", errors="replace"),
                    strict=False,
                )
                loader = data.get("quilt_loader") or {}
                if loader.get("id"):
                    ids.add(str(loader["id"]).lower())
                client_only = client_only or (data.get("minecraft") or {}).get("environment") == "client"
                for dep in loader.get("depends") or []:
                    dep_id = dep if isinstance(dep, str) else (dep or {}).get("id")
                    if dep_id and not (isinstance(dep, dict) and dep.get("optional")):
                        required.add(str(dep_id).lower())
            for meta in ("META-INF/mods.toml", "META-INF/neoforge.mods.toml"):
                if meta not in names:
                    continue
                is_neoforge_toml = meta == "META-INF/neoforge.mods.toml"
                try:
                    raw = read_zip_limited(archive, meta, MAX_MOD_METADATA_BYTES).decode("utf-8", errors="replace")
                    data = tomllib.loads(raw)
                except (tomllib.TOMLDecodeError, InstallError):
                    continue
                if data.get("clientSideOnly") is True:
                    client_only = True
                for mod in table_list(data.get("mods")):
                    if mod.get("modId"):
                        ids.add(str(mod["modId"]).lower())
                    if mod.get("clientSideOnly") is True:
                        client_only = True
                # the spec's `[[dependencies.<modId>]]`, or a bare `[[dependencies]]` array some mods ship
                deps = data.get("dependencies")
                for group in deps.values() if isinstance(deps, dict) else [deps]:
                    for dep in table_list(group):
                        if "type" in dep:
                            mandatory = str(dep.get("type", "")).lower() == "required"
                        elif "mandatory" in dep:
                            mandatory = dep.get("mandatory") is True
                        else:
                            # NeoForge neoforge.mods.toml defaults dependency `type` to "required".
                            mandatory = is_neoforge_toml
                        if mandatory and str(dep.get("side", "BOTH")).upper() != "CLIENT" and dep.get("modId"):
                            required.add(str(dep["modId"]).lower())
    except (zipfile.BadZipFile, OSError, ValueError, AttributeError, TypeError, InstallError) as err:
        # metadata in a shape not handled above: the jar is simply not treated as client-only
        log(f"could not inspect {jar.name}: {err}")
    return ids, client_only, required


def excluded_by_admin(jar, ids):
    name = jar.name.lower()
    for pattern in EXCLUDE_PATTERNS:
        if fnmatch.fnmatch(name, pattern) or pattern in ids:
            return True
    return False


def remove_client_only_mods():
    mods_dir = safe_dest("mods")
    if not mods_dir.is_dir():
        return []
    jars = [jar for jar in sorted(mods_dir.glob("*.jar")) if not jar.is_symlink() and jar.is_file()]
    metadata = {jar: read_mod_metadata(jar) for jar in jars}

    candidates = {}
    for jar, (ids, client_only, _) in metadata.items():
        if excluded_by_admin(jar, ids):
            candidates[jar] = "excluded by the panel administrator"
        elif client_only:
            candidates[jar] = "declared client-only"
        elif ids & KNOWN_CLIENT_ONLY:
            candidates[jar] = "known client-only mod"

    # Keep candidates another remaining mod depends on.
    required = set()
    for jar, (_, _, deps) in metadata.items():
        if jar not in candidates:
            required |= deps
    changed = True
    while changed:
        changed = False
        for jar in list(candidates):
            ids, _, deps = metadata[jar]
            if ids & required and candidates[jar] != "excluded by the panel administrator":
                log(f"keeping {jar.name}: required by another mod")
                del candidates[jar]
                required |= deps
                changed = True

    for jar, reason in candidates.items():
        log(f"removing {jar.name} ({reason})")
        jar.unlink(missing_ok=True)
    return sorted(jar.name for jar in candidates)


# ---------------------------------------------------------------------- main


def read_previous_marker():
    try:
        marker = safe_dest(MARKER.name)
        if not marker.is_file() or marker.stat().st_size > MAX_MANIFEST_BYTES:
            return None
        return json.loads(marker.read_text(encoding="utf-8"))
    except (OSError, ValueError, InstallError):
        return None


def write_missing_file(missing):
    if not missing:
        remove_path(safe_dest(MISSING_FILE.name, allow_leaf_symlink=True))
        return
    lines = [
        "The following modpack files block third-party downloads on CurseForge and could not be",
        "downloaded automatically. Download them manually and upload them to the listed folder.",
        "",
    ]
    for item in missing:
        lines.append(f"- {item['name']}: {item['file']} -> {item['target']}")
        lines.append(f"  {item['url']}")
    atomic_write_text(MISSING_FILE.name, "\n".join(lines) + "\n")


def main():
    validate_server_jarfile(SERVER_JARFILE)
    if SOURCE not in ("modrinth", "curseforge", "upload"):
        raise InstallError(f"unknown modpack source {SOURCE!r}")
    if INSTALL_MODE not in ("replace", "wipe"):
        raise InstallError(f"unknown install mode {INSTALL_MODE!r}")
    if SOURCE != "upload":
        allowed = MRPACK_HOSTS if SOURCE == "modrinth" else CURSEFORGE_HOSTS
        if not host_allowed(PACK_URL, allowed):
            raise InstallError(f"modpack download host is not allowed: {host_of(PACK_URL)}")

    log(
        f"installing {PACK_NAME} {VERSION_NAME} from {SOURCE} "
        f"({'clean install' if INSTALL_MODE == 'wipe' else 'replacing the previous modpack'})"
    )
    ROOT.mkdir(parents=True, exist_ok=True)
    previous = None if INSTALL_MODE == "wipe" else read_previous_marker()
    tmp = ensure_tmp_isolated()
    # Start with a clean staging directory inside container-local TMP.
    for entry in list(tmp.iterdir()):
        remove_path(entry)

    try:
        # Phase 1: Acquire & stage everything into TMP before touching existing server files.
        pack_path = tmp / "pack.zip"
        if SOURCE == "upload":
            progress(2, "Reading uploaded modpack")
            upload_src = safe_dest(UPLOAD_ARCHIVE)
            if not upload_src.is_file():
                raise InstallError(f"uploaded modpack archive {UPLOAD_ARCHIVE} not found")
            shutil.copyfile(upload_src, pack_path)
        else:
            progress(2, "Downloading modpack")
            pack_allowed = MRPACK_DOWNLOAD_HOSTS if SOURCE == "modrinth" else CURSEFORGE_HOSTS
            download(
                PACK_URL,
                pack_path,
                {"sha1": PACK_SHA1} if PACK_SHA1 else None,
                allowed_hosts=pack_allowed,
            )

        user_edited_configs = set()
        prev_config_hashes = {}
        config_hashes = {}
        preserved_configs = set()

        with zipfile.ZipFile(pack_path) as archive:
            progress(6, "Reading modpack")
            if SOURCE == "upload":
                pack = parse_uploaded_archive(archive)
            elif SOURCE == "modrinth":
                pack = parse_modrinth(archive)
            else:
                pack = parse_curseforge(archive)
            loader = pack["loader"]
            log(
                f"pack targets Minecraft {pack['minecraft'] or 'unknown'}"
                + (f" with {loader[0]} {loader[1]}" if loader else " without a mod loader")
            )
            for name in pack["client_skipped"]:
                log(f"skipping client-only file {name}")

            progress(10, "Downloading files")
            stage_files(pack["files"])

            loader_plan = None
            if loader:
                progress(72, f"Staging {loader[0]}")
                loader_plan = prepare_loader(loader[0], loader[1], pack["minecraft"])

            # Phase 2: All downloads and verifications succeeded; swap staged files onto ROOT.
            if INSTALL_MODE == "wipe":
                progress(76, "Wiping previous server files")
                wipe_server_root()
            else:
                progress(76, "Replacing previous installation")
                user_edited_configs, prev_config_hashes = detect_user_edited_configs(previous)
                # Invalidate the old marker before mutating files so an interrupted swap
                # never leaves a broken server claiming the previous modpack is still intact.
                marker_dest = safe_dest(MARKER.name, allow_leaf_symlink=True)
                if marker_dest.is_file() and not marker_dest.is_symlink():
                    shutil.copyfile(marker_dest, tmp / "previous-marker.json")
                remove_path(marker_dest)
                remove_previous_install(previous)

            protected_decided = {}
            datapacks_placed = move_staged(
                protected_decided,
                user_edited_configs=user_edited_configs,
                config_hashes=config_hashes,
                preserved_configs=preserved_configs,
            )

            progress(80, "Applying overrides")
            override_paths = set()
            managed = apply_overrides(
                archive,
                pack["overrides"],
                override_paths,
                protected_decided,
                user_edited_configs=user_edited_configs,
                config_hashes=config_hashes,
                preserved_configs=preserved_configs,
            )

        for rel_str in user_edited_configs:
            if rel_str not in config_hashes and rel_str in prev_config_hashes:
                try:
                    if safe_dest(rel_str).is_file():
                        config_hashes[rel_str] = prev_config_hashes[rel_str]
                except InstallError:
                    pass

        if loader_plan:
            progress(84, f"Installing {loader_plan['loader']}")
            apply_loader(loader_plan)

        progress(95, "Removing client-only mods")
        removed = remove_client_only_mods()

        if ACCEPT_EULA:
            atomic_write_text("eula.txt", "eula=true\n")

        write_missing_file(pack["missing"])
        pack_display_name = (
            PACK_NAME
            if (PACK_NAME and (SOURCE != "upload" or PACK_NAME != "Modpack"))
            else (pack["name"] or "Uploaded Modpack")
        )
        marker = {
            "source": SOURCE,
            "project_id": PROJECT_ID or ("upload" if SOURCE == "upload" else ""),
            "version_id": VERSION_ID or (pack["version"] if SOURCE == "upload" else ""),
            "name": pack_display_name,
            "version_name": VERSION_NAME or pack["version"],
            "icon_url": ICON_URL or None,
            "minecraft_version": pack["minecraft"] or None,
            "loader": loader[0] if loader else None,
            "loader_version": loader[1] if loader else None,
            "installed_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
            "managed": sorted(set(managed) | {"mods"}),
            "datapacks": sorted(datapacks_placed),
            "removed_client_mods": removed,
            "missing_files": [item["file"] for item in pack["missing"]],
            "missing_file_details": [
                {
                    "file": item["file"],
                    "project_id": item["project_id"],
                    "file_id": item["file_id"],
                    "url": item["url"],
                    "sha1": item["sha1"],
                    "fingerprint": item["fingerprint"],
                }
                for item in pack["missing"]
            ],
            "managed_config_hashes": dict(sorted(config_hashes.items())),
            "preserved_configs": sorted(preserved_configs),
            "files": tracked_mod_files(pack["files"], override_paths),
        }
        atomic_write_text(MARKER.name, json.dumps(marker, indent=2) + "\n")

        if SOURCE == "upload":
            remove_path(safe_dest(UPLOAD_ARCHIVE, allow_leaf_symlink=True))

        progress(100, "Done")
        if pack["missing"]:
            log(f"WARNING: {len(pack['missing'])} file(s) must be downloaded manually, see {MISSING_FILE.name}")
        log(f"installed {marker['name']} {marker['version_name']} ({len(pack['files'])} files)")
    finally:
        cleanup_tmp()


if __name__ == "__main__":
    try:
        main()
    except InstallError as err:
        log(f"installation failed: {err}")
        report_failure(str(err))
        cleanup_tmp(remove_workdir=True)
        sys.exit(1)
    except Exception as err:  # noqa: BLE001 - surface anything unexpected in the console
        log(f"installation failed unexpectedly: {err!r}")
        report_failure(f"unexpected error: {err}")
        cleanup_tmp(remove_workdir=True)
        sys.exit(1)
    else:
        cleanup_tmp(remove_workdir=True)
