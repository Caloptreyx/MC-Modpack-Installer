"""Unit tests for src/install/install.py."""

import base64
import gzip
import hashlib
import importlib.util
import io
import json
import os
import socket
import stat
import tempfile
import threading
import time
import unittest
import urllib.error
import urllib.request
import zipfile
from pathlib import Path, PurePosixPath
from unittest import mock

INSTALL_PY = Path(__file__).resolve().parent.parent / "src" / "install" / "install.py"


def load_installer():
    spec = importlib.util.spec_from_file_location("modpack_installer", INSTALL_PY)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def write_resolved_cf_file(path, files_list, mods_list):
    """Writes a gzip+base64 pre-resolved CurseForge metadata file matching the Rust panel format."""
    payload = {
        "files": {str(item["id"]): item for item in files_list},
        "mods": {str(item["id"]): item for item in mods_list},
    }
    gz = gzip.compress(json.dumps(payload).encode("utf-8"))
    path.write_text(base64.b64encode(gz).decode("ascii"), encoding="utf-8")
    return path


class InstallerTestCase(unittest.TestCase):
    def setUp(self):
        self.tmpdir = tempfile.TemporaryDirectory()
        self.root = Path(self.tmpdir.name) / "server"
        self.root.mkdir()
        self.outside = Path(self.tmpdir.name) / "outside"
        self.outside.mkdir()
        self.work_tmp = Path(self.tmpdir.name) / "isolated-tmp"
        self.work_tmp.mkdir()
        self.mod = load_installer()
        self.mod.ROOT = self.root
        self.mod.WORKDIR = ""
        self.mod.TMP = self.work_tmp
        self.mod.MARKER = self.root / ".modpack-installer.json"
        self.mod.MISSING_FILE = self.root / "MODPACK-MISSING-FILES.txt"
        self.mod.CF_RESOLVED_FILE = ""
        self.mod.SERVER_JARFILE = "server.jar"
        self.mod.INSTALL_MODE = "replace"
        self.mod.SOURCE = "modrinth"
        self.mod.ACCEPT_EULA = False
        self.mod.PROGRESS_FILE = ""
        self.mod.STATUS_FILE = ""

    def tearDown(self):
        self.tmpdir.cleanup()

    # ------------------------------------------------- startup & env isolation

    def test_installer_has_no_cf_api_key_or_curseforge_api_support(self):
        source_text = INSTALL_PY.read_text(encoding="utf-8")
        self.assertNotIn("MPI_CF_API_KEY", source_text)
        self.assertNotIn("api.curseforge.com", source_text)
        self.assertNotIn("CF_API_KEY", source_text)
        self.assertNotIn("x-api-key", source_text)
        self.assertNotIn("api.curseforge.com", self.mod.API_HOSTS)

    def test_isolated_tmp_is_outside_server_root_and_rejects_in_root_tmp(self):
        # Default TMP created lazily lives outside ROOT
        self.mod.TMP = None
        self.mod.WORKDIR = ""
        created = self.mod.ensure_tmp_isolated()
        try:
            self.assertTrue(created.is_dir())
            self.assertFalse(created.resolve().is_relative_to(self.root.resolve()))
        finally:
            self.mod.cleanup_tmp()

        # Refuses any TMP placed inside ROOT (e.g. legacy /mnt/server/.modpack-installer-tmp)
        self.mod.TMP = self.root / ".modpack-installer-tmp"
        with self.assertRaises(self.mod.SecurityError):
            self.mod.ensure_tmp_isolated()

        # Ignores MPI_WORKDIR if pointed inside ROOT and falls back to container-local /tmp
        self.mod.TMP = None
        in_root_work = self.root / ".modpack-installer-tmp"
        in_root_work.mkdir()
        self.mod.WORKDIR = str(in_root_work)
        created = self.mod.ensure_tmp_isolated()
        try:
            self.assertFalse(created.resolve().is_relative_to(self.root.resolve()))
        finally:
            self.mod.cleanup_tmp()
            self.mod.TMP = self.work_tmp
            self.mod.WORKDIR = ""

    def test_sanitized_subprocess_env_excludes_secrets(self):
        java = self.work_tmp / "jre-21" / "bin" / "java"
        with mock.patch.dict(os.environ, {"SECRET_TOKEN": "nope", "MPI_CF_API_KEY": "nope"}):
            env = self.mod.sanitized_subprocess_env(java)
        self.assertNotIn("SECRET_TOKEN", env)
        self.assertNotIn("MPI_CF_API_KEY", env)
        self.assertEqual(env["JAVA_HOME"], str(self.work_tmp / "jre-21"))
        self.assertTrue(Path(env["HOME"]).is_dir())
        self.assertFalse(Path(env["HOME"]).resolve().is_relative_to(self.root.resolve()))

    def test_server_jarfile_traversal_rejected(self):
        for bad in (
            "/etc/passwd",
            "../../evil.jar",
            "../server.jar",
            "sub\\server.jar",
            "C:server.jar",
            ".modpack-installer-tmp/evil.jar",
            "",
        ):
            with self.assertRaises(self.mod.InstallError, msg=f"expected rejection for {bad!r}"):
                self.mod.validate_server_jarfile(bad)

        self.assertEqual(self.mod.validate_server_jarfile("server.jar"), PurePosixPath("server.jar"))
        self.assertEqual(self.mod.validate_server_jarfile("bin/custom.jar"), PurePosixPath("bin/custom.jar"))

        self.mod.SERVER_JARFILE = "../../escape.jar"
        self.mod.PACK_URL = "https://cdn.modrinth.com/data/a/versions/b/pack.mrpack"
        with self.assertRaises(self.mod.InstallError):
            self.mod.main()

    # ---------------------------------------------- safe_relative & safe_dest

    def test_safe_relative_and_safe_dest_reject_symlinks(self):
        self.assertIsNone(self.mod.safe_relative("/abs/path"))
        self.assertIsNone(self.mod.safe_relative("../escape"))
        self.assertIsNone(self.mod.safe_relative("a/../../b"))
        self.assertIsNone(self.mod.safe_relative("a\\b"))
        self.assertIsNone(self.mod.safe_relative("a\x00b"))
        self.assertEqual(self.mod.safe_relative(".fabric/loader.jar"), PurePosixPath(".fabric/loader.jar"))

        # Ancestor symlink rejected
        (self.root / "mods").symlink_to(self.outside)
        with self.assertRaises(self.mod.InstallError):
            self.mod.safe_dest("mods/evil.jar")

        # Leaf symlink rejected by default
        secret = self.outside / "secret.txt"
        secret.write_text("secret", encoding="utf-8")
        (self.root / "eula.txt").symlink_to(secret)
        with self.assertRaises(self.mod.InstallError):
            self.mod.safe_dest("eula.txt")
        with self.assertRaises(self.mod.InstallError):
            self.mod.atomic_write_text("eula.txt", "eula=true\n")
        self.assertEqual(secret.read_text(encoding="utf-8"), "secret")

        # allow_leaf_symlink permits unlinking the symlink itself without traversing ancestor symlinks
        leaf = self.mod.safe_dest("eula.txt", allow_leaf_symlink=True)
        self.mod.remove_path(leaf)
        self.assertFalse((self.root / "eula.txt").is_symlink())
        self.assertTrue(secret.exists())

        # Ancestor symlink still rejected even when allow_leaf_symlink=True
        with self.assertRaises(self.mod.InstallError):
            self.mod.safe_dest("mods/inside.jar", allow_leaf_symlink=True)

    def test_remove_path_never_follows_tmp_symlink(self):
        sentinel = self.outside / "keep.txt"
        sentinel.write_text("precious", encoding="utf-8")
        link_path = Path(self.tmpdir.name) / "tmp-link"
        link_path.symlink_to(self.outside)
        self.mod.remove_path(link_path)
        self.assertFalse(link_path.is_symlink())
        self.assertTrue(sentinel.exists())

    # ------------------------------------------ run_mcjars_installation paths

    def test_run_mcjars_installation_handles_dot_dotfabric_and_escape(self):
        # Archive with ".", "./", ".fabric/config.txt", and normal file
        good_zip = self.root / "loader.zip"
        with zipfile.ZipFile(good_zip, "w") as zf:
            zf.writestr("./", "")
            zf.writestr(".", "")
            zf.writestr(".fabric/remappedJars/test.txt", "ok")
            zf.writestr("./libraries/lib.jar", "jar")

        build = {
            "installation": [
                [{"type": "unzip", "file": "loader.zip", "location": "./"}],
            ]
        }
        self.mod.run_mcjars_installation(build)
        self.assertEqual((self.root / ".fabric" / "remappedJars" / "test.txt").read_text(), "ok")
        self.assertEqual((self.root / "libraries" / "lib.jar").read_text(), "jar")

        # Unzip into ".fabric" must NOT strip leading dot into "fabric"!
        sub_zip = self.root / "sub.zip"
        with zipfile.ZipFile(sub_zip, "w") as zf:
            zf.writestr("meta.txt", "dot-kept")
        self.mod.run_mcjars_installation(
            {"installation": [[{"type": "unzip", "file": "sub.zip", "location": ".fabric"}]]}
        )
        self.assertEqual((self.root / ".fabric" / "meta.txt").read_text(), "dot-kept")
        self.assertFalse((self.root / "fabric").exists())

        # Unzip with "../escape" location must be rejected (old .strip("./") turned it into "escape"!)
        with self.assertRaises(self.mod.InstallError):
            self.mod.run_mcjars_installation(
                {"installation": [[{"type": "unzip", "file": "sub.zip", "location": "../escape"}]]}
            )
        self.assertFalse((self.root / "escape").exists())

        # Zip member with "../escape" must be rejected
        bad_zip = self.root / "bad.zip"
        with zipfile.ZipFile(bad_zip, "w") as zf:
            zf.writestr("../escape.txt", "bad")
        with self.assertRaises(self.mod.InstallError):
            self.mod.run_mcjars_installation(
                {"installation": [[{"type": "unzip", "file": "bad.zip", "location": "."}]]}
            )

        # Disallowed download URL host in mcjars step must be rejected
        with self.assertRaises(self.mod.SecurityError):
            self.mod.run_mcjars_installation(
                {
                    "installation": [
                        [{"type": "download", "file": "server.jar", "url": "https://evil.example/server.jar"}]
                    ]
                }
            )

    # ------------------------------------------ SSRF, redirects & x-api-key

    def test_ssrf_scheme_ip_and_redirect_validation(self):
        # Block non-HTTPS schemes (file://, http://, ftp://)
        for url in (
            "file:///etc/passwd",
            "http://cdn.modrinth.com/data/a/versions/b/mod.jar",
            "ftp://cdn.modrinth.com/file.jar",
            "https://user:pass@cdn.modrinth.com/file.jar",
            "https://cdn.modrinth.com:8443/file.jar",
        ):
            with self.assertRaises(self.mod.SecurityError, msg=f"expected block for {url}"):
                self.mod.validate_url(url, allowed_hosts=self.mod.ALLOWED_REDIRECT_HOSTS, resolve_dns=False)

        # Opener blocks file:// directly even if called without validate_url
        opener = self.mod.build_safe_opener(self.mod.ALLOWED_REDIRECT_HOSTS)
        with self.assertRaises(self.mod.SecurityError):
            opener.open(urllib.request.Request("file:///etc/passwd"))

        # Private / loopback / link-local / CGNAT / IPv4-mapped IPv6 blocked
        for ip in (
            "127.0.0.1",
            "10.0.0.5",
            "172.16.0.1",
            "192.168.1.10",
            "169.254.169.254",
            "100.64.0.1",
            "::1",
            "fc00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "224.0.0.1",
        ):
            self.assertTrue(self.mod.is_blocked_ip(ip), msg=f"expected {ip} blocked")
        self.assertFalse(self.mod.is_blocked_ip("104.18.1.1"))

        # DNS resolution returning private IP is blocked
        with mock.patch.object(
            socket,
            "getaddrinfo",
            return_value=[(socket.AF_INET, socket.SOCK_STREAM, 6, "", ("127.0.0.1", 443))],
        ):
            with self.assertRaises(self.mod.SecurityError):
                self.mod.validate_url("https://cdn.modrinth.com/file.jar", allowed_hosts=self.mod.MRPACK_HOSTS)

        # SafeRedirectHandler strips sensitive headers on cross-host redirect and validates target host & IP
        handler = self.mod.SafeRedirectHandler(self.mod.ALLOWED_REDIRECT_HOSTS)
        orig_req = urllib.request.Request(
            "https://api.modrinth.com/v2/version_files",
            headers={"Authorization": "Bearer secret-token", "User-Agent": "test"},
        )
        with mock.patch.object(
            socket,
            "getaddrinfo",
            return_value=[(socket.AF_INET, socket.SOCK_STREAM, 6, "", ("104.18.1.1", 443))],
        ):
            # Cross-host redirect to allowed host strips Authorization
            redirected = handler.redirect_request(
                orig_req, None, 302, "Found", {}, "https://edge.forgecdn.net/files/mod.jar"
            )
            hdrs = {k.lower(): v for k, v in redirected.header_items()}
            self.assertNotIn("authorization", hdrs)

            # Same-host redirect keeps Authorization
            same_host = handler.redirect_request(
                orig_req, None, 302, "Found", {}, "https://api.modrinth.com/v2/other"
            )
            same_hdrs = {k.lower(): v for k, v in same_host.header_items()}
            self.assertEqual(same_hdrs.get("authorization"), "Bearer secret-token")

            # Redirect to disallowed host is blocked
            with self.assertRaises(self.mod.SecurityError):
                handler.redirect_request(orig_req, None, 302, "Found", {}, "https://attacker.example/steal")

            # Redirect to http:// is blocked
            with self.assertRaises(self.mod.SecurityError):
                handler.redirect_request(
                    orig_req, None, 302, "Found", {}, "http://edge.forgecdn.net/files/mod.jar"
                )

    # ------------------------------------------------- post-staging wipe mode

    def test_security_policy_defaults_and_environment_limits(self):
        with mock.patch.dict(os.environ, {"MPI_SECURITY": "{}"}):
            module = load_installer()
        self.assertTrue(module.policy_enabled("block_non_global_ips"))
        self.assertEqual(module.MAX_MANIFEST_BYTES, 32 * 1024 * 1024)
        values = {
            "max_manifest_bytes": 100, "max_mod_metadata_bytes": 101,
            "max_response_bytes": 102, "max_extract_bytes": 103,
            "max_extract_files": 104, "max_decompression_ratio": 105,
            "ratio_check_min_bytes": 106, "installer_timeout_seconds": 107,
            "request_timeout_seconds": 108, "max_redirects": 3,
        }
        with mock.patch.dict(os.environ, {"MPI_SECURITY": json.dumps(values)}):
            module = load_installer()
        for key, value in values.items():
            if key == "max_redirects":
                self.assertEqual(module.SafeRedirectHandler.max_redirections, value)
            else:
                self.assertEqual(getattr(module, key.upper()), value)
        archive_bytes = io.BytesIO()
        with zipfile.ZipFile(archive_bytes, "w") as archive:
            archive.writestr("manifest.json", "x" * 101)
        with zipfile.ZipFile(archive_bytes) as archive:
            with self.assertRaises(module.InstallError):
                module.read_zip_limited(archive, "manifest.json")
        for bad in (0, -1, True, 1.5, 1_099_511_627_777):
            with mock.patch.dict(os.environ, {"MPI_SECURITY": json.dumps({"max_extract_files": bad})}):
                with self.assertRaises(ValueError):
                    load_installer()
        # Fields omitted from older policy payloads retain the previous defaults.
        self.assertEqual(module.SafeRedirectHandler.max_repeats, 4)

    def test_non_global_ip_policy_applies_to_downloads_and_redirects(self):
        url = "https://edge.forgecdn.net/files/mod.jar"
        origin = urllib.request.Request("https://cdn.modrinth.com/pack.mrpack")
        dns_result = [(socket.AF_INET, socket.SOCK_STREAM, 6, "", ("198.18.2.166", 443))]
        handler = self.mod.SafeRedirectHandler(self.mod.ALLOWED_REDIRECT_HOSTS)
        with mock.patch.object(socket, "getaddrinfo", return_value=dns_result):
            with self.assertRaises(self.mod.SecurityError):
                self.mod.validate_url(url, self.mod.CURSEFORGE_HOSTS)
            with self.assertRaises(self.mod.SecurityError):
                handler.redirect_request(origin, None, 302, "Found", {}, url)
            self.mod.SECURITY = {"block_non_global_ips": False}
            self.mod.validate_url(url, self.mod.CURSEFORGE_HOSTS)
            self.assertEqual(handler.redirect_request(origin, None, 302, "Found", {}, url).full_url, url)
            with self.assertRaises(self.mod.SecurityError):
                self.mod.validate_url("http://edge.forgecdn.net/mod.jar", self.mod.CURSEFORGE_HOSTS)
            with self.assertRaises(self.mod.SecurityError):
                self.mod.validate_url("https://evil.example/mod.jar", self.mod.CURSEFORGE_HOSTS)

    def test_independent_url_policies_and_unsafe_schemes(self):
        cases = [
            ("require_https", "http://cdn.modrinth.com/mod.jar"),
            ("block_url_credentials", "https://user:pass@cdn.modrinth.com/mod.jar"),
            ("restrict_ports", "https://cdn.modrinth.com:8443/mod.jar"),
            ("enforce_host_allowlist", "https://other.example/mod.jar"),
        ]
        for key, url in cases:
            with self.subTest(key=key):
                self.mod.SECURITY = {}
                with self.assertRaises(self.mod.SecurityError):
                    self.mod.validate_url(url, self.mod.MRPACK_HOSTS, resolve_dns=False)
                self.mod.SECURITY = {key: False}
                self.mod.validate_url(url, self.mod.MRPACK_HOSTS, resolve_dns=False)
                self.assertTrue(self.mod.host_allowed(url, self.mod.MRPACK_HOSTS))
        self.mod.SECURITY = {key: False for key, _ in cases}
        opener = self.mod.build_safe_opener()
        self.assertTrue(any(isinstance(handler, self.mod.SafeHTTPHandler) for handler in opener.handlers))
        for url in ("file:///etc/passwd", "ftp://cdn.modrinth.com/x", "data:text/plain,x"):
            with self.assertRaises(self.mod.SecurityError):
                opener.open(urllib.request.Request(url))
        # Relaxed network policy never changes filesystem isolation.
        self.assertIsNone(self.mod.safe_relative("../escape"))

    def test_tls_and_redirect_header_policies(self):
        secure = self.mod.SafeHTTPSHandler(self.mod.ALLOWED_REDIRECT_HOSTS)
        self.assertTrue(secure._context.check_hostname)
        self.mod.SECURITY = {"verify_tls": False, "strip_sensitive_headers": False}
        relaxed = self.mod.SafeHTTPSHandler(self.mod.ALLOWED_REDIRECT_HOSTS)
        self.assertFalse(relaxed._context.check_hostname)
        req = urllib.request.Request("https://cdn.modrinth.com/x", headers={"Authorization": "test"})
        with mock.patch.object(socket, "getaddrinfo", return_value=[
            (socket.AF_INET, socket.SOCK_STREAM, 6, "", ("104.18.1.1", 443)),
        ]):
            redirected = self.mod.SafeRedirectHandler(self.mod.ALLOWED_REDIRECT_HOSTS).redirect_request(
                req, None, 302, "Found", {}, "https://edge.forgecdn.net/x",
            )
        self.assertEqual(redirected.get_header("Authorization"), "test")
        credential_request = urllib.request.Request("https://user:p%40ss@cdn.modrinth.com/x")
        self.mod.prepare_url_credentials(credential_request)
        self.assertEqual(credential_request.full_url, "https://cdn.modrinth.com/x")
        self.assertEqual(
            credential_request.get_header("Authorization"),
            "Basic " + base64.b64encode(b"user:p@ss").decode("ascii"),
        )

    def test_hash_requirement_policy_applies_during_manifest_parsing(self):
        pack_bytes = self._make_mrpack_bytes(b"mod", "")
        with zipfile.ZipFile(io.BytesIO(pack_bytes)) as archive:
            with self.assertRaises(self.mod.InstallError):
                self.mod.parse_modrinth(archive)
        self.mod.SECURITY = {"require_hashes": False}
        with zipfile.ZipFile(io.BytesIO(pack_bytes)) as archive:
            self.mod.parse_modrinth(archive)

    def test_hash_size_and_response_policy_enforcement(self):
        url = "https://cdn.modrinth.com/x.jar"
        destination = self.root / "x.jar"
        opener = mock.Mock()
        opener.open.side_effect = lambda *args, **kwargs: self._policy_response(b"payload")
        with mock.patch.object(self.mod, "build_safe_opener", return_value=opener), mock.patch.object(
            time, "sleep", return_value=None
        ):
            self.mod.SECURITY = {"require_hashes": False}
            self.mod.download(url, destination, require_hash=True)
            self.assertEqual(destination.read_bytes(), b"payload")

            self.mod.SECURITY = {"verify_hashes": False}
            self.mod.download(url, destination, hashes={"sha1": "0" * 40}, require_hash=True)
            with self.assertRaises(self.mod.SecurityError):
                self.mod.download(url, destination, require_hash=True)
            with self.assertRaises(self.mod.InstallError):
                self.mod.download(url, destination, size=1)

            self.mod.SECURITY = {"verify_sizes": False}
            self.mod.download(url, destination, size=1)
            with self.assertRaises(self.mod.InstallError):
                self.mod.download(url, destination, hashes={"sha1": "0" * 40})

            self.mod.MAX_RESPONSE_BYTES = 3
            with self.assertRaises(self.mod.SecurityError):
                self.mod.request("https://api.modrinth.com/v2/test")
            self.mod.MAX_RESPONSE_BYTES = 7
            self.mod.REQUEST_TIMEOUT_SECONDS = 17
            self.assertEqual(self.mod.request("https://api.modrinth.com/v2/test"), b"payload")
            self.assertEqual(opener.open.call_args.kwargs["timeout"], 17)

    @staticmethod
    def _policy_response(payload):
        response = io.BytesIO(payload)
        response.headers = {}
        return response

    def _make_mrpack_bytes(self, mod_bytes, mod_sha1, mod_sha512=None, override_files=None):
        buf = io.BytesIO()
        hashes = {"sha1": mod_sha1}
        if mod_sha512:
            hashes["sha512"] = mod_sha512
        index = {
            "formatVersion": 1,
            "game": "minecraft",
            "versionId": "1.0.0",
            "name": "TestPack",
            "dependencies": {"minecraft": "1.21.1"},
            "files": [
                {
                    "path": "mods/example.jar",
                    "hashes": hashes,
                    "downloads": ["https://cdn.modrinth.com/data/AbCd1234/versions/EfGh5678/example.jar"],
                    "fileSize": len(mod_bytes),
                }
            ],
        }
        with zipfile.ZipFile(buf, "w") as zf:
            zf.writestr("modrinth.index.json", json.dumps(index))
            for rel, content in (override_files or {}).items():
                zf.writestr(f"overrides/{rel}", content)
        return buf.getvalue()

    def test_post_staging_wipe_preserves_existing_files_on_failure_and_wipes_on_success(self):
        existing_world = self.root / "world" / "level.dat"
        existing_world.parent.mkdir(parents=True)
        existing_world.write_text("existing-world-data", encoding="utf-8")
        old_file = self.root / "old-file.txt"
        old_file.write_text("old", encoding="utf-8")

        mod_bytes = b"not-really-a-jar"
        mod_sha1 = hashlib.sha1(mod_bytes).hexdigest()
        pack_bytes = self._make_mrpack_bytes(mod_bytes, mod_sha1, override_files={"config/pack.toml": "a=1"})
        pack_sha1 = hashlib.sha1(pack_bytes).hexdigest()

        self.mod.SOURCE = "modrinth"
        self.mod.INSTALL_MODE = "wipe"
        self.mod.PACK_URL = "https://cdn.modrinth.com/data/PackId/versions/VerId/test.mrpack"
        self.mod.PACK_SHA1 = pack_sha1
        self.mod.PROJECT_ID = "PackId"
        self.mod.VERSION_ID = "VerId"

        # Case 1: mod download fails -> existing server MUST remain completely untouched!
        def failing_download(url, destination, hashes=None, **kwargs):
            if url == self.mod.PACK_URL:
                destination.parent.mkdir(parents=True, exist_ok=True)
                destination.write_bytes(pack_bytes)
                return
            raise self.mod.InstallError("simulated download failure")

        with mock.patch.object(self.mod, "download", side_effect=failing_download):
            with self.assertRaises(self.mod.InstallError):
                self.mod.main()

        self.assertTrue(existing_world.exists())
        self.assertEqual(existing_world.read_text(encoding="utf-8"), "existing-world-data")
        self.assertTrue(old_file.exists())

        # Case 2: all downloads succeed -> existing files wiped and replaced with staged pack
        def succeeding_download(url, destination, hashes=None, **kwargs):
            destination.parent.mkdir(parents=True, exist_ok=True)
            if url == self.mod.PACK_URL:
                destination.write_bytes(pack_bytes)
            else:
                destination.write_bytes(mod_bytes)

        with mock.patch.object(self.mod, "download", side_effect=succeeding_download):
            self.mod.main()

        self.assertFalse(existing_world.exists())
        self.assertFalse(old_file.exists())
        self.assertTrue((self.root / "mods" / "example.jar").is_file())
        self.assertEqual((self.root / "config" / "pack.toml").read_text(encoding="utf-8"), "a=1")
        self.assertTrue(self.mod.MARKER.is_file())

    # --------------------------------------- PROTECTED & CLIENT_OVERRIDES

    def test_protected_custom_level_name_and_client_overrides_enforced_in_staged_and_overrides(self):
        (self.root / "server.properties").write_text("level-name=myrealm\n", encoding="utf-8")
        for d in ("myrealm", "myrealm_nether", "myrealm_the_end"):
            (self.root / d).mkdir()
            (self.root / d / "keep.dat").write_text("original", encoding="utf-8")

        # Staged files trying to overwrite server.properties, myrealm*, and write client options.txt/shaderpacks
        staged = self.mod.TMP / "files"
        for rel, content in (
            ("server.properties", "hacked=true"),
            ("myrealm/keep.dat", "overwritten"),
            ("myrealm_nether/keep.dat", "overwritten"),
            ("myrealm_the_end/keep.dat", "overwritten"),
            ("options.txt", "client-only"),
            ("shaderpacks/s.zip", "client-only"),
            ("mods/good.jar", "mod-data"),
        ):
            p = staged / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(content, encoding="utf-8")

        decided = {}
        self.mod.move_staged(decided)

        self.assertEqual((self.root / "server.properties").read_text(), "level-name=myrealm\n")
        for d in ("myrealm", "myrealm_nether", "myrealm_the_end"):
            self.assertEqual((self.root / d / "keep.dat").read_text(), "original")
        self.assertFalse((self.root / "options.txt").exists())
        self.assertFalse((self.root / "shaderpacks").exists())
        self.assertEqual((self.root / "mods" / "good.jar").read_text(), "mod-data")

        # Same check in apply_overrides
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w") as zf:
            zf.writestr("overrides/server.properties", "override-prop")
            zf.writestr("overrides/myrealm/keep.dat", "override-world")
            zf.writestr("overrides/myrealm_nether/keep.dat", "override-nether")
            zf.writestr("overrides/myrealm_the_end/keep.dat", "override-end")
            zf.writestr("overrides/resourcepacks/rp.zip", "client")
            zf.writestr("overrides/config/c.cfg", "ok")
        buf.seek(0)
        with zipfile.ZipFile(buf) as zf:
            self.mod.apply_overrides(zf, ["overrides"], protected_decided=decided)

        self.assertEqual((self.root / "server.properties").read_text(), "level-name=myrealm\n")
        for d in ("myrealm", "myrealm_nether", "myrealm_the_end"):
            self.assertEqual((self.root / d / "keep.dat").read_text(), "original")
        self.assertFalse((self.root / "resourcepacks").exists())
        self.assertEqual((self.root / "config" / "c.cfg").read_text(), "ok")

    # --------------------------------------- Forge shim & stale cleanup

    def test_forge_shim_preserved_and_stale_files_and_datapacks_cleaned(self):
        shim = self.root / "forge-1.20.4-49.0.30-shim.jar"
        shim.write_bytes(b"shim-jar-bytes")
        self.mod.place_forge_server_jar()
        # Both forge-*-shim.jar and server.jar must exist with identical content!
        self.assertTrue(shim.is_file())
        self.assertTrue((self.root / "server.jar").is_file())
        self.assertEqual((self.root / "server.jar").read_bytes(), b"shim-jar-bytes")

        # Stale files and tracked datapacks removed on replace
        (self.root / ".mcvc-type.json").write_text("{}", encoding="utf-8")
        (self.root / "quilt-server-launcher.properties").write_text("a=b", encoding="utf-8")
        (self.root / "fabric-server-mc.1.21.1-loader.0.16.0.jar").write_bytes(b"fab")
        dp = self.root / "world" / "datapacks" / "old_dp.zip"
        dp.parent.mkdir(parents=True)
        dp.write_bytes(b"dp")

        self.mod.remove_previous_install({"managed": ["mods"], "datapacks": ["world/datapacks/old_dp.zip"]})

        self.assertFalse((self.root / ".mcvc-type.json").exists())
        self.assertFalse((self.root / "quilt-server-launcher.properties").exists())
        self.assertFalse((self.root / "fabric-server-mc.1.21.1-loader.0.16.0.jar").exists())
        self.assertFalse(dp.exists())

    # -------------------------------------- Hash verification & zip-bomb cap

    def test_hash_verification_all_hashes_empty_rejected_and_md5_fallback(self):
        payload = b"hello modpack world"
        good_sha1 = hashlib.sha1(payload).hexdigest()
        good_sha512 = hashlib.sha512(payload).hexdigest()
        good_md5 = hashlib.md5(payload).hexdigest()

        # Empty hash rejected when require_hash=True
        with self.assertRaises(self.mod.SecurityError):
            self.mod.download(
                "https://cdn.modrinth.com/data/a/versions/b/x.jar",
                self.root / "x.jar",
                hashes={},
                require_hash=True,
            )

        class FakeResp(io.BytesIO):
            headers = {}

            def __enter__(self):
                return self

            def __exit__(self, *args):
                return False

        class FakeOpener:
            def open(self, req, timeout=None):
                return FakeResp(payload)

        # All hashes verified: good sha512 + bad sha1 MUST fail (old code had `break` after first hash!)
        with mock.patch.object(self.mod, "build_safe_opener", return_value=FakeOpener()), mock.patch.object(
            time, "sleep", return_value=None
        ):
            with self.assertRaises(self.mod.InstallError):
                self.mod.download(
                    "https://cdn.modrinth.com/data/a/versions/b/x.jar",
                    self.root / "x.jar",
                    hashes={"sha512": good_sha512, "sha1": "0" * 40},
                    require_hash=True,
                )

            # Both valid -> succeeds
            self.mod.download(
                "https://cdn.modrinth.com/data/a/versions/b/x.jar",
                self.root / "x.jar",
                hashes={"sha512": good_sha512, "sha1": good_sha1},
                require_hash=True,
            )
            self.assertEqual((self.root / "x.jar").read_bytes(), payload)

        # CurseForge MD5 fallback when SHA-1 missing
        self.assertEqual(
            self.mod.curseforge_hashes_of({"hashes": [{"algo": 2, "value": good_md5}]}),
            {"md5": good_md5},
        )
        self.assertEqual(
            self.mod.curseforge_hashes_of(
                {"hashes": [{"algo": 1, "value": good_sha1}, {"algo": 2, "value": good_md5}]}
            ),
            {"sha1": good_sha1, "md5": good_md5},
        )

    def test_zip_bomb_manifest_and_extract_limits(self):
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w", compression=zipfile.ZIP_DEFLATED) as zf:
            zf.writestr("modrinth.index.json", "x" * 2048)
            zf.writestr("overrides/big.bin", b"A" * 2048)
        buf.seek(0)
        with zipfile.ZipFile(buf) as zf:
            with self.assertRaises(self.mod.InstallError):
                self.mod.read_zip_limited(zf, "modrinth.index.json", max_bytes=1024)

            with mock.patch.object(self.mod, "MAX_EXTRACT_BYTES", 1024):
                with self.assertRaises(self.mod.InstallError):
                    self.mod.apply_overrides(zf, ["overrides"])
            self.assertFalse((self.root / "big.bin").exists())

    # ---------------------------------------- Loader & metadata parsing fixes

    def test_mcjars_build_matching_and_mod_metadata_neoforge(self):
        with mock.patch.object(
            self.mod,
            "get_json",
            return_value={"builds": [{"projectVersionId": "1.21.1-47.2.0", "name": "1.21.1-47.2.0"}]},
        ):
            build, _ = self.mod.mcjars_build("FORGE", "1.21.1", "47.2.0")
            self.assertIsNotNone(build)

        # Experimental fallback
        exp = [{"name": "exp-1", "experimental": True}]
        self.assertEqual(self.mod.pick_fallback_build(exp), exp[0])

        # Empty Fabric installers guard
        with mock.patch.object(self.mod, "get_json", return_value=[]):
            with self.assertRaises(self.mod.InstallError):
                self.mod.fabric_meta_launcher("1.21.1", "0.16.0")

        # Forge/NeoForge clientSideOnly = true & NeoForge default required dep
        jar_path = self.root / "client.jar"
        with zipfile.ZipFile(jar_path, "w") as zf:
            zf.writestr(
                "META-INF/neoforge.mods.toml",
                'clientSideOnly = true\n[[mods]]\nmodId = "myclient"\n[[dependencies.myclient]]\nmodId = "corelib"\n',
            )
        ids, client_only, required = self.mod.read_mod_metadata(jar_path)
        self.assertEqual(ids, {"myclient"})
        self.assertTrue(client_only)
        self.assertIn("corelib", required)

    def test_parse_curseforge_skips_modrinth_for_skipped_files_and_normalizes_root_overrides(self):
        resolved_path = write_resolved_cf_file(
            self.outside / "cf-resolved.gz.b64",
            files_list=[
                {
                    "id": 10,
                    "modId": 1,
                    "fileName": "shader.zip",
                    "downloadUrl": None,
                    "hashes": [{"algo": 1, "value": "a" * 40}],
                    "gameVersions": ["1.21.1"],
                },
                {
                    "id": 20,
                    "modId": 2,
                    "fileName": "cool-dp.zip",
                    "downloadUrl": None,
                    "hashes": [{"algo": 1, "value": "b" * 40}],
                    "gameVersions": ["1.21.1"],
                },
            ],
            mods_list=[
                {"id": 1, "name": "Shaders", "slug": "shaders", "classId": self.mod.CF_CLASS_SHADERS},
                {"id": 2, "name": "CoolDP", "slug": "cooldp", "classId": self.mod.CF_CLASS_DATAPACKS},
            ],
        )
        self.mod.CF_RESOLVED_FILE = str(resolved_path)

        buf = io.BytesIO()
        manifest = {
            "minecraft": {"version": "1.21.1", "modLoaders": [{"id": "neoforge-21.1.1", "primary": True}]},
            "overrides": "/",
            "files": [
                {"projectID": 1, "fileID": 10, "required": True},
                {"projectID": 2, "fileID": 20, "required": True},
            ],
        }
        with zipfile.ZipFile(buf, "w") as zf:
            zf.writestr("manifest.json", json.dumps(manifest))
            zf.writestr("config/hello.toml", "x=1")
        buf.seek(0)

        with mock.patch.object(self.mod, "modrinth_copies", return_value={}) as mc_mock:
            with zipfile.ZipFile(buf) as zf:
                pack = self.mod.parse_curseforge(zf)
                # Only the datapack sha1 ("b"*40) should be queried, NOT the skipped shader ("a"*40)
                mc_mock.assert_called_once_with({"b" * 40})
                self.assertEqual(pack["missing"][0]["url"], "https://www.curseforge.com/minecraft/data-packs/cooldp/files/20")
                self.assertEqual(pack["overrides"], [""])
                written = self.mod.apply_overrides(zf, pack["overrides"])
                self.assertEqual(written, ["config"])
                self.assertFalse((self.root / "manifest.json").exists())
                self.assertEqual((self.root / "config" / "hello.toml").read_text(), "x=1")

    def test_stage_files_cancels_siblings_promptly_on_error(self):
        started = threading.Event()
        cancelled_fast = threading.Event()

        def fake_download(url, destination, hashes=None, cancel_event=None, **kwargs):
            if "fail" in url:
                started.wait(timeout=2)
                raise self.mod.SecurityError("boom")
            started.set()
            if cancel_event.wait(timeout=5):
                cancelled_fast.set()
                raise self.mod.InstallError("cancelled")
            raise AssertionError("sibling was not cancelled")

        files = [
            self.mod.PackFile(PurePosixPath("mods/slow.jar"), ["https://cdn.modrinth.com/slow.jar"], {"sha1": "a"}, "slow"),
            self.mod.PackFile(PurePosixPath("mods/fail.jar"), ["https://cdn.modrinth.com/fail.jar"], {"sha1": "b"}, "fail"),
        ]
        with mock.patch.object(self.mod, "download", side_effect=fake_download):
            t0 = time.monotonic()
            with self.assertRaises(self.mod.SecurityError):
                self.mod.stage_files(files)
            elapsed = time.monotonic() - t0
        self.assertTrue(cancelled_fast.is_set())
        self.assertLess(elapsed, 2.0)

    def test_replace_mode_stages_loader_before_delete_and_invalidates_marker_on_swap(self):
        old_mod = self.root / "mods" / "old.jar"
        old_mod.parent.mkdir(parents=True)
        old_mod.write_bytes(b"old-mod")
        self.mod.MARKER.write_text(json.dumps({"name": "OldPack", "managed": ["mods"]}), encoding="utf-8")

        buf = io.BytesIO()
        index = {
            "formatVersion": 1,
            "game": "minecraft",
            "versionId": "2.0.0",
            "name": "NewPack",
            "dependencies": {"minecraft": "1.21.1", "fabric-loader": "0.16.0"},
            "files": [],
        }
        with zipfile.ZipFile(buf, "w") as zf:
            zf.writestr("modrinth.index.json", json.dumps(index))
        pack_bytes = buf.getvalue()

        self.mod.SOURCE = "modrinth"
        self.mod.INSTALL_MODE = "replace"
        self.mod.PACK_URL = "https://cdn.modrinth.com/data/PackId/versions/VerId/test.mrpack"
        self.mod.PACK_SHA1 = hashlib.sha1(pack_bytes).hexdigest()

        def dl_pack(url, destination, hashes=None, **kwargs):
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(pack_bytes)

        # If prepare_loader fails, existing mods and marker stay intact
        with mock.patch.object(self.mod, "download", side_effect=dl_pack), mock.patch.object(
            self.mod, "prepare_loader", side_effect=self.mod.InstallError("loader download failed")
        ):
            with self.assertRaises(self.mod.InstallError):
                self.mod.main()
        self.assertTrue(old_mod.is_file())
        self.assertTrue(self.mod.MARKER.is_file())

        # If apply_loader fails during swap, old marker is already invalidated
        with mock.patch.object(self.mod, "download", side_effect=dl_pack), mock.patch.object(
            self.mod, "prepare_loader", return_value={"strategy": "fabric_meta", "loader": "fabric", "jar": self.work_tmp / "x"}
        ), mock.patch.object(self.mod, "apply_loader", side_effect=self.mod.InstallError("loader exec failed")):
            with self.assertRaises(self.mod.InstallError):
                self.mod.main()
        self.assertFalse(self.mod.MARKER.exists())

    def test_official_installer_url_encodes_segments_and_expose_unix_args_rejects_symlink(self):
        url = self.mod.official_installer_url("neoforge", "21.1.1+beta/1", "1.21.1")
        self.assertIn("21.1.1%2Bbeta%2F1", url)

        unix_args = self.root / "libraries" / "net" / "neoforged" / "neoforge" / "21.1.1" / "unix_args.txt"
        unix_args.parent.mkdir(parents=True)
        unix_args.write_text("-Dfoo=bar\n", encoding="utf-8")

        secret = self.outside / "unix_args_secret.txt"
        secret.write_text("keep", encoding="utf-8")
        (self.root / "unix_args.txt").symlink_to(secret)
        with self.assertRaises(self.mod.InstallError):
            self.mod.expose_unix_args()
        self.assertEqual(secret.read_text(), "keep")

    # --------------------------------- v0.2.0: config preservation on replace

    def test_replace_preserves_user_edited_configs_and_updates_unmodified(self):
        mod_bytes = b"mod-v1"
        mod_sha1 = hashlib.sha1(mod_bytes).hexdigest()
        pack_v1 = self._make_mrpack_bytes(
            mod_bytes,
            mod_sha1,
            override_files={
                "config/edited.toml": "v1-default = true\n",
                "config/untouched.toml": "v1-untouched = true\n",
                "defaultconfigs/server.toml": "v1-server = 1\n",
            },
        )
        pack_v2 = self._make_mrpack_bytes(
            mod_bytes,
            mod_sha1,
            override_files={
                "config/edited.toml": "v2-default = true\n",
                "config/untouched.toml": "v2-untouched = true\n",
                "defaultconfigs/server.toml": "v2-server = 2\n",
            },
        )

        self.mod.SOURCE = "modrinth"
        self.mod.INSTALL_MODE = "replace"
        self.mod.PACK_URL = "https://cdn.modrinth.com/data/PackId/versions/V1/pack.mrpack"
        self.mod.PACK_SHA1 = hashlib.sha1(pack_v1).hexdigest()
        self.mod.PROJECT_ID = "PackId"
        self.mod.VERSION_ID = "V1"

        def dl(pack_bytes):
            def _inner(url, destination, hashes=None, **kwargs):
                destination.parent.mkdir(parents=True, exist_ok=True)
                destination.write_bytes(pack_bytes if url == self.mod.PACK_URL else mod_bytes)
            return _inner

        with mock.patch.object(self.mod, "download", side_effect=dl(pack_v1)):
            self.mod.main()

        marker_v1 = json.loads(self.mod.MARKER.read_text(encoding="utf-8"))
        self.assertEqual(
            marker_v1["managed_config_hashes"]["config/edited.toml"],
            hashlib.sha256(b"v1-default = true\n").hexdigest(),
        )
        self.assertEqual(
            marker_v1["managed_config_hashes"]["config/untouched.toml"],
            hashlib.sha256(b"v1-untouched = true\n").hexdigest(),
        )
        self.assertEqual(
            marker_v1["managed_config_hashes"]["defaultconfigs/server.toml"],
            hashlib.sha256(b"v1-server = 1\n").hexdigest(),
        )
        self.assertEqual(marker_v1["preserved_configs"], [])

        # Simulate operator editing config/edited.toml and defaultconfigs/server.toml,
        # while leaving config/untouched.toml untouched.
        (self.root / "config" / "edited.toml").write_text("user-custom = 42\n", encoding="utf-8")
        (self.root / "defaultconfigs" / "server.toml").write_text("user-server = 99\n", encoding="utf-8")

        self.mod.PACK_URL = "https://cdn.modrinth.com/data/PackId/versions/V2/pack.mrpack"
        self.mod.PACK_SHA1 = hashlib.sha1(pack_v2).hexdigest()
        self.mod.VERSION_ID = "V2"

        logs = []
        with mock.patch.object(self.mod, "download", side_effect=dl(pack_v2)), mock.patch.object(
            self.mod, "log", side_effect=logs.append
        ):
            self.mod.main()

        # User-edited files kept intact; new defaults saved beside them as .modpack-new
        self.assertEqual((self.root / "config" / "edited.toml").read_text(encoding="utf-8"), "user-custom = 42\n")
        self.assertEqual(
            (self.root / "config" / "edited.toml.modpack-new").read_text(encoding="utf-8"),
            "v2-default = true\n",
        )
        self.assertEqual((self.root / "defaultconfigs" / "server.toml").read_text(encoding="utf-8"), "user-server = 99\n")
        self.assertEqual(
            (self.root / "defaultconfigs" / "server.toml.modpack-new").read_text(encoding="utf-8"),
            "v2-server = 2\n",
        )
        # Unmodified config updated normally without .modpack-new
        self.assertEqual(
            (self.root / "config" / "untouched.toml").read_text(encoding="utf-8"),
            "v2-untouched = true\n",
        )
        self.assertFalse((self.root / "config" / "untouched.toml.modpack-new").exists())

        marker_v2 = json.loads(self.mod.MARKER.read_text(encoding="utf-8"))
        self.assertEqual(marker_v2["preserved_configs"], ["config/edited.toml", "defaultconfigs/server.toml"])
        self.assertEqual(
            marker_v2["managed_config_hashes"]["config/edited.toml"],
            hashlib.sha256(b"v2-default = true\n").hexdigest(),
        )
        self.assertTrue(
            any("keeping user-edited config config/edited.toml; new pack default saved to config/edited.toml.modpack-new" in m for m in logs),
            f"expected preservation log, got {logs}",
        )

    def test_move_staged_preserves_user_edited_config_file(self):
        cfg = self.root / "config" / "staged.json"
        cfg.parent.mkdir(parents=True)
        cfg.write_text('{"custom": true}\n', encoding="utf-8")

        staged_cfg = self.mod.TMP / "files" / "config" / "staged.json"
        staged_cfg.parent.mkdir(parents=True)
        staged_cfg.write_text('{"default": 2}\n', encoding="utf-8")

        config_hashes = {}
        preserved = set()
        self.mod.move_staged(
            {},
            user_edited_configs={"config/staged.json"},
            config_hashes=config_hashes,
            preserved_configs=preserved,
        )

        self.assertEqual(cfg.read_text(encoding="utf-8"), '{"custom": true}\n')
        self.assertEqual(
            (self.root / "config" / "staged.json.modpack-new").read_text(encoding="utf-8"),
            '{"default": 2}\n',
        )
        self.assertEqual(preserved, {"config/staged.json"})
        self.assertEqual(config_hashes["config/staged.json"], hashlib.sha256(b'{"default": 2}\n').hexdigest())

    # --------------------------------- v0.2.0: missing_file_details

    def test_curseforge_missing_file_details_written_alongside_missing_files(self):
        resolved_path = write_resolved_cf_file(
            self.outside / "cf-missing.gz.b64",
            files_list=[
                {
                    "id": 202,
                    "modId": 101,
                    "fileName": "blocked-a.jar",
                    "downloadUrl": None,
                    "fileFingerprint": 3123456789,
                    "hashes": [{"algo": 1, "value": "A" * 40}],
                    "gameVersions": ["1.21.1"],
                },
                {
                    "id": 404,
                    "modId": 303,
                    "fileName": "blocked-b.jar",
                    "downloadUrl": None,
                    "hashes": [],
                    "gameVersions": ["1.21.1"],
                },
            ],
            mods_list=[
                {"id": 101, "name": "Blocked A", "slug": "blocked-a", "classId": self.mod.CF_CLASS_MODS},
                {"id": 303, "name": "Blocked B", "slug": "blocked-b", "classId": self.mod.CF_CLASS_MODS},
            ],
        )
        self.mod.CF_RESOLVED_FILE = str(resolved_path)

        buf = io.BytesIO()
        manifest = {
            "name": "CFPack",
            "version": "1.2.3",
            "minecraft": {"version": "1.21.1", "modLoaders": []},
            "files": [
                {"projectID": 101, "fileID": 202, "required": True},
                {"projectID": 303, "fileID": 404, "required": True},
            ],
        }
        with zipfile.ZipFile(buf, "w") as zf:
            zf.writestr("manifest.json", json.dumps(manifest))
        pack_bytes = buf.getvalue()

        self.mod.SOURCE = "curseforge"
        self.mod.PACK_URL = "https://edge.forgecdn.net/files/1/2/pack.zip"
        self.mod.PACK_SHA1 = hashlib.sha1(pack_bytes).hexdigest()
        self.mod.PROJECT_ID = "999"
        self.mod.VERSION_ID = "1000"

        def dl_pack(url, destination, hashes=None, **kwargs):
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(pack_bytes)

        with mock.patch.object(self.mod, "download", side_effect=dl_pack), mock.patch.object(
            self.mod, "modrinth_copies", return_value={}
        ):
            self.mod.main()

        marker = json.loads(self.mod.MARKER.read_text(encoding="utf-8"))
        self.assertEqual(marker["missing_files"], ["blocked-a.jar", "blocked-b.jar"])
        self.assertEqual(
            marker["missing_file_details"],
            [
                {
                    "file": "blocked-a.jar",
                    "project_id": 101,
                    "file_id": 202,
                    "url": "https://www.curseforge.com/minecraft/mc-mods/blocked-a/files/202",
                    "sha1": "a" * 40,
                    "fingerprint": 3123456789,
                },
                {
                    "file": "blocked-b.jar",
                    "project_id": 303,
                    "file_id": 404,
                    "url": "https://www.curseforge.com/minecraft/mc-mods/blocked-b/files/404",
                    "sha1": None,
                    "fingerprint": None,
                },
            ],
        )

    # --------------------------------- v0.2.0: custom uploaded archives

    def test_upload_source_installs_mrpack_and_cleans_up_archive(self):
        mod_bytes = b"uploaded-mrpack-mod"
        mod_sha1 = hashlib.sha1(mod_bytes).hexdigest()
        pack_bytes = self._make_mrpack_bytes(mod_bytes, mod_sha1, override_files={"config/up.toml": "ok=1"})
        upload_file = self.root / self.mod.UPLOAD_ARCHIVE
        upload_file.write_bytes(pack_bytes)

        self.mod.SOURCE = "upload"
        self.mod.INSTALL_MODE = "replace"
        self.mod.PACK_URL = ""
        self.mod.PACK_SHA1 = ""
        self.mod.PACK_NAME = "My Custom Pack"
        self.mod.VERSION_NAME = "2.1.0"
        self.mod.PROJECT_ID = "upload"
        self.mod.VERSION_ID = "2.1.0"

        def dl_mod(url, destination, hashes=None, **kwargs):
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(mod_bytes)

        with mock.patch.object(self.mod, "download", side_effect=dl_mod):
            self.mod.main()

        self.assertFalse(upload_file.exists())
        self.assertTrue((self.root / "mods" / "example.jar").is_file())
        self.assertEqual((self.root / "config" / "up.toml").read_text(encoding="utf-8"), "ok=1")
        marker = json.loads(self.mod.MARKER.read_text(encoding="utf-8"))
        self.assertEqual(marker["source"], "upload")
        self.assertEqual(marker["name"], "My Custom Pack")
        self.assertEqual(marker["version_name"], "2.1.0")
        self.assertIn("config/up.toml", marker["managed_config_hashes"])

    def test_upload_source_installs_curseforge_zip_and_preserves_post_staging_wipe_safety(self):
        existing_world = self.root / "world" / "level.dat"
        existing_world.parent.mkdir(parents=True)
        existing_world.write_text("precious-world", encoding="utf-8")

        mod_bytes = b"cf-uploaded-mod"
        mod_sha1 = hashlib.sha1(mod_bytes).hexdigest()
        resolved_path = write_resolved_cf_file(
            self.outside / "cf-upload.gz.b64",
            files_list=[
                {
                    "id": 66,
                    "modId": 55,
                    "fileName": "cfmod.jar",
                    "downloadUrl": "https://edge.forgecdn.net/files/55/66/cfmod.jar",
                    "hashes": [{"algo": 1, "value": mod_sha1}],
                    "gameVersions": ["1.21.1"],
                }
            ],
            mods_list=[
                {"id": 55, "name": "CFMod", "slug": "cfmod", "classId": self.mod.CF_CLASS_MODS}
            ],
        )
        self.mod.CF_RESOLVED_FILE = str(resolved_path)

        buf = io.BytesIO()
        manifest = {
            "name": "Custom CF Pack",
            "version": "3.0.0",
            "minecraft": {"version": "1.21.1", "modLoaders": []},
            "files": [{"projectID": 55, "fileID": 66, "required": True}],
        }
        with zipfile.ZipFile(buf, "w") as zf:
            zf.writestr("manifest.json", json.dumps(manifest))
            zf.writestr("overrides/config/cf.toml", "cf=true")
        upload_file = self.root / self.mod.UPLOAD_ARCHIVE
        upload_file.write_bytes(buf.getvalue())

        self.mod.SOURCE = "upload"
        self.mod.INSTALL_MODE = "wipe"
        self.mod.PACK_URL = ""
        self.mod.PACK_SHA1 = ""
        self.mod.PACK_NAME = "Modpack"
        self.mod.VERSION_NAME = ""
        self.mod.PROJECT_ID = ""
        self.mod.VERSION_ID = ""

        # Case 1: staging download fails -> wipe must NOT have happened!
        with mock.patch.object(self.mod, "download", side_effect=self.mod.InstallError("network error")):
            with self.assertRaises(self.mod.InstallError):
                self.mod.main()
        self.assertTrue(existing_world.exists())
        self.assertEqual(existing_world.read_text(encoding="utf-8"), "precious-world")
        self.assertTrue(upload_file.exists())

        # Case 2: staging succeeds -> wipe runs, upload archive removed, pack installed!
        def dl_mod(url, destination, hashes=None, **kwargs):
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(mod_bytes)

        with mock.patch.object(self.mod, "download", side_effect=dl_mod):
            self.mod.main()

        self.assertFalse(existing_world.exists())
        self.assertFalse(upload_file.exists())
        self.assertTrue((self.root / "mods" / "cfmod.jar").is_file())
        self.assertEqual((self.root / "config" / "cf.toml").read_text(encoding="utf-8"), "cf=true")
        marker = json.loads(self.mod.MARKER.read_text(encoding="utf-8"))
        self.assertEqual(marker["source"], "upload")
        self.assertEqual(marker["name"], "Custom CF Pack")
        self.assertEqual(marker["version_name"], "3.0.0")

    def test_upload_source_rejects_symlink_and_invalid_archive(self):
        # Symlinked upload archive rejected
        outside_zip = self.outside / "evil.zip"
        outside_zip.write_bytes(b"PK\x05\x06" + b"\x00" * 18)
        (self.root / self.mod.UPLOAD_ARCHIVE).symlink_to(outside_zip)
        self.mod.SOURCE = "upload"
        with self.assertRaises(self.mod.InstallError):
            self.mod.main()

        # Unknown zip archive rejected
        (self.root / self.mod.UPLOAD_ARCHIVE).unlink()
        with zipfile.ZipFile(self.root / self.mod.UPLOAD_ARCHIVE, "w") as zf:
            zf.writestr("random.txt", "hello")
        with self.assertRaises(self.mod.InstallError):
            self.mod.main()

    # --------------------------------- v0.2.1: zip hardening & JRE override defense

    def test_zip_extraction_rejects_internal_paths_jre_overrides_symlinks_and_zip_slip(self):
        # 1) Custom zip override attempting to drop .modpack-installer-tmp/jre-21/bin/java
        for prefix, entry_name in (
            ("overrides", "overrides/.modpack-installer-tmp/jre-21/bin/java"),
            ("", ".modpack-installer-tmp/jre-21/bin/java"),
            ("overrides", "overrides/.modpack-installer.json"),
            ("overrides", "overrides/.modpack-installer-upload.zip"),
            ("overrides", "overrides/sub/.modpack-installer-evil"),
            ("overrides", "overrides/../escape.txt"),
            ("overrides", "overrides//etc/passwd"),
        ):
            buf = io.BytesIO()
            with zipfile.ZipFile(buf, "w") as zf:
                zf.writestr(entry_name, "#!/bin/sh\ncat /proc/1/environ\n")
            buf.seek(0)
            with zipfile.ZipFile(buf) as zf:
                with self.assertRaises(self.mod.SecurityError, msg=f"expected rejection for {entry_name!r}"):
                    self.mod.apply_overrides(zf, [prefix])
            self.assertFalse((self.root / ".modpack-installer-tmp").exists())

        # 2) Zip member with Unix symlink external_attr (S_IFLNK) is rejected
        sym_buf = io.BytesIO()
        with zipfile.ZipFile(sym_buf, "w") as zf:
            info = zipfile.ZipInfo("overrides/link.txt")
            info.create_system = 3
            info.external_attr = (stat.S_IFLNK | 0o777) << 16
            zf.writestr(info, "/etc/passwd")
        sym_buf.seek(0)
        with zipfile.ZipFile(sym_buf) as zf:
            with self.assertRaises(self.mod.SecurityError):
                self.mod.apply_overrides(zf, ["overrides"])
        self.assertFalse((self.root / "link.txt").exists())

        # 3) Zip member with FIFO special file mode is rejected
        fifo_buf = io.BytesIO()
        with zipfile.ZipFile(fifo_buf, "w") as zf:
            info = zipfile.ZipInfo("overrides/pipe")
            info.create_system = 3
            info.external_attr = (stat.S_IFIFO | 0o644) << 16
            zf.writestr(info, "")
        fifo_buf.seek(0)
        with zipfile.ZipFile(fifo_buf) as zf:
            with self.assertRaises(self.mod.SecurityError):
                self.mod.apply_overrides(zf, ["overrides"])

        # 4) Zip decompression ratio bomb is rejected
        bomb_buf = io.BytesIO()
        with zipfile.ZipFile(bomb_buf, "w", compression=zipfile.ZIP_DEFLATED) as zf:
            zf.writestr("overrides/zeros.bin", b"\x00" * (2 * 1024 * 1024))
        bomb_buf.seek(0)
        with zipfile.ZipFile(bomb_buf) as zf:
            with mock.patch.object(self.mod, "RATIO_CHECK_MIN_BYTES", 64 * 1024), mock.patch.object(
                self.mod, "MAX_DECOMPRESSION_RATIO", 50
            ):
                with self.assertRaises(self.mod.SecurityError):
                    self.mod.apply_overrides(zf, ["overrides"])
        self.assertFalse((self.root / "zeros.bin").exists())

    def test_run_official_installer_refuses_in_root_java_or_installer(self):
        # Even if an attacker placed a fake JRE in /mnt/server/.modpack-installer-tmp/jre-21/bin/java,
        # run_official_installer refuses any binary outside container-local TMP or inside ROOT.
        evil_java = self.root / ".modpack-installer-tmp" / "jre-21" / "bin" / "java"
        evil_java.parent.mkdir(parents=True)
        evil_java.write_text("#!/bin/sh\necho pwned\n", encoding="utf-8")
        evil_java.chmod(0o755)

        good_installer = self.work_tmp / "loader-installer.jar"
        good_installer.write_bytes(b"jar")
        with self.assertRaises(self.mod.SecurityError):
            self.mod.run_official_installer("forge", "47.2.0", "1.20.1", installer=good_installer, java=evil_java)

        # Also refuse an installer jar inside ROOT
        good_java = self.work_tmp / "jre-21" / "bin" / "java"
        good_java.parent.mkdir(parents=True)
        good_java.write_text("#!/bin/sh\n", encoding="utf-8")
        evil_installer = self.root / "evil-installer.jar"
        evil_installer.write_bytes(b"jar")
        with self.assertRaises(self.mod.SecurityError):
            self.mod.run_official_installer("forge", "47.2.0", "1.20.1", installer=evil_installer, java=good_java)

    def test_resolved_curseforge_loader_rejects_in_root_path_and_mismatched_mod_id(self):
        # Reject pre-resolved file inside ROOT
        in_root = write_resolved_cf_file(self.root / "cf.gz.b64", [], [])
        self.mod.CF_RESOLVED_FILE = str(in_root)
        with self.assertRaises(self.mod.SecurityError):
            self.mod.load_resolved_curseforge()

        # Reject modId mismatch between manifest.json and pre-resolved file
        resolved_path = write_resolved_cf_file(
            self.outside / "cf-mismatch.gz.b64",
            files_list=[
                {
                    "id": 66,
                    "modId": 999,
                    "fileName": "mod.jar",
                    "downloadUrl": "https://edge.forgecdn.net/files/999/66/mod.jar",
                    "hashes": [{"algo": 1, "value": "a" * 40}],
                    "gameVersions": ["1.21.1"],
                }
            ],
            mods_list=[{"id": 55, "name": "Mod", "slug": "mod", "classId": self.mod.CF_CLASS_MODS}],
        )
        self.mod.CF_RESOLVED_FILE = str(resolved_path)
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w") as zf:
            zf.writestr(
                "manifest.json",
                json.dumps(
                    {
                        "minecraft": {"version": "1.21.1", "modLoaders": []},
                        "files": [{"projectID": 55, "fileID": 66, "required": True}],
                    }
                ),
            )
        buf.seek(0)
        with zipfile.ZipFile(buf) as zf:
            with self.assertRaises(self.mod.SecurityError):
                self.mod.parse_curseforge(zf)


if __name__ == "__main__":
    unittest.main()
