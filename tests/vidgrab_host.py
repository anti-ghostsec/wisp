"""Checks of the VidGrab helper's settings rules (run by .github/build-linux.sh
with WISP_CHECK=1): settings must never run other programs or touch files
outside the download folder."""

import base64
import hashlib
import os
import shutil
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "plugins", "vidgrab", "host"))
import vidgrab_host as v  # noqa: E402


class ExtraArgs(unittest.TestCase):
    def test_allowed(self):
        self.assertEqual(v.extra_args(""), [])
        self.assertEqual(v.extra_args("--limit-rate 5M -N 4"), ["--limit-rate", "5M", "-N", "4"])
        self.assertEqual(v.extra_args("--format=bv*+ba --no-mtime"), ["--format", "bv*+ba", "--no-mtime"])
        self.assertEqual(v.extra_args("-f 'bv*[height<=720]+ba'"), ["-f", "bv*[height<=720]+ba"])

    def test_refused(self):
        for text in [
            "--exec 'rm -rf ~'", "--exec=touch /tmp/x", "--exe x", "--exec-before-download x",
            "-o /etc/x", "-P /", "--paths /", "--config-locations /tmp/c", "--downloader aria2c",
            "--downloader-args x", "--postprocessor-args x", "--ppa x", "--use-postprocessor x",
            "--plugin-dirs /tmp", "--batch-file f", "-a f", "--cookies /tmp/c", "--load-info-json f",
            "--ffmpeg-location /tmp/x", "https://example.com", "-N", "--no-mtime=1", "'unclosed",
        ]:
            with self.subTest(text=text), self.assertRaises(RuntimeError):
                v.extra_args(text)

    def test_values_are_not_options(self):
        # A value that looks like an option stays the value of the one before.
        self.assertEqual(v.extra_args("-f --exec"), ["-f", "--exec"])


class Template(unittest.TestCase):
    def test_inside_folder(self):
        for t in ["%(title)s.%(ext)s", "%(uploader)s/%(title)s.%(ext)s"]:
            self.assertEqual(v.safe_template(t), t)

    def test_escapes(self):
        for t in ["/etc/%(title)s", "~/x", "../x", "a/../b", "a\\..\\b"]:
            with self.subTest(t=t), self.assertRaises(RuntimeError):
                v.safe_template(t)


class YtdlpPath(unittest.TestCase):
    def test_only_ytdlp(self):
        self.assertTrue(v.is_ytdlp_name("/home/me/bin/yt-dlp"))
        self.assertTrue(v.is_ytdlp_name("/opt/yt-dlp_linux"))
        for p in ["/bin/sh", "/usr/bin/python3", "/tmp/yt-dlp.sh", "/tmp/not-yt-dlp"]:
            self.assertFalse(v.is_ytdlp_name(p), p)
        self.assertNotEqual(v.find_ytdlp("/bin/sh"), ["/bin/sh"])


class FfmpegRoute(unittest.TestCase):
    """ffmpeg follows http:// proxies only; with others it must reach nothing."""

    def allowed(self, route):
        args = v.ffmpeg_route_args(route)
        self.assertEqual(args[0], "--downloader-args")
        return args[1].removeprefix("ffmpeg_i:-protocol_whitelist ").split(",")

    def test_routes(self):
        for r in ["socks5h://127.0.0.1:9050", "socks4a://127.0.0.1:9050", "https://proxy:443"]:
            with self.subTest(r=r):
                self.assertFalse({"http", "https", "tcp", "tls", "udp", "rtmp"} & set(self.allowed(r)))
        web = self.allowed("http://127.0.0.1:7890")
        self.assertIn("https", web)
        self.assertFalse({"rtmp", "udp", "rtp", "srt"} & set(web))
        self.assertEqual(v.ffmpeg_route_args("direct"), [])

    def test_the_environments_proxy_counts_without_a_route(self):
        kept = dict(os.environ)
        try:
            for name in list(os.environ):
                if name.lower() in v.PROXY_VARS:
                    del os.environ[name]
            self.assertEqual(v.ffmpeg_route_args(None), [])
            os.environ["all_proxy"] = "socks5h://127.0.0.1:9050"
            self.assertNotIn("https", self.allowed(None))
        finally:
            os.environ.clear()
            os.environ.update(kept)

    def test_in_the_command(self):
        with tempfile.TemporaryDirectory() as d:
            msg = {"url": "https://example.com/v", "route": "socks5h://127.0.0.1:9050", "options": {"outputDir": d}}
            cmd, _ = v.build_download_cmd(["yt-dlp"], msg)
            self.assertIn("ffmpeg_i:-protocol_whitelist " + v.FFMPEG_LOCAL, cmd)
            self.assertTrue(cmd[cmd.index("-f") + 1].endswith(")" + v.NO_PROXY_FORMATS))
            self.assertEqual(cmd[-2:], ["--", "https://example.com/v"])


class HttpsOnly(unittest.TestCase):
    def test_web_addresses_go_over_https(self):
        self.assertEqual(v.https_url("https://a.com/x"), "https://a.com/x")
        self.assertEqual(v.https_url("http://a.com/x"), "https://a.com/x")
        self.assertEqual(v.https_url("http://u@a.com:80/x"), "https://u@a.com:80/x")
        self.assertEqual(v.https_url("http://localhost:8000/x"), "http://localhost:8000/x")
        self.assertEqual(v.https_url("http://192.168.1.2/v"), "http://192.168.1.2/v")
        self.assertEqual(v.https_url("http://127.0.0.1@evil.com/"), "https://127.0.0.1@evil.com/")
        for bad in ["file:///etc/passwd", "ftp://a.com/", "", None, "javascript:x"]:
            self.assertIsNone(v.https_url(bad), bad)

    def test_http_page_is_refused_or_upgraded(self):
        sent = []
        v.send, v.find_ytdlp = sent.append, lambda *_: None
        msg = {"id": "j", "url": "file:///etc/passwd", "options": {}}
        v.handle_download(msg)
        self.assertIn("https://", sent[-1]["error"])


class CookiesFile(unittest.TestCase):
    def test_kept_in_a_private_folder_in_memory(self):
        runtime = tempfile.mkdtemp()
        old = os.environ.get("XDG_RUNTIME_DIR")
        os.environ["XDG_RUNTIME_DIR"] = runtime
        try:
            path = v.save_cookies("# Netscape HTTP Cookie File\n")
            self.assertTrue(path.startswith(runtime + "/"))
            self.assertEqual(os.stat(os.path.dirname(path)).st_mode & 0o777, 0o700)
            self.assertEqual(os.stat(path).st_mode & 0o777, 0o600)
            v.forget_cookies(path)
            self.assertFalse(os.path.exists(os.path.dirname(path)))
            # No runtime folder: no file at all.
            del os.environ["XDG_RUNTIME_DIR"]
            self.assertIsNone(v.save_cookies("x"))
        finally:
            if old is not None:
                os.environ["XDG_RUNTIME_DIR"] = old
            os.rmdir(runtime)

    def test_never_another_browsers(self):
        self.assertEqual(v.cookie_args({}), [])
        self.assertEqual(v.cookie_args({"cookiesFromBrowser": "firefox"}), [])


    def test_settings_cannot_name_one(self):
        sent = []
        v.send, v.find_ytdlp = sent.append, lambda *_: None
        msg = {"id": "j", "url": "https://example.com", "options": {"cookiesFile": "/home/me/precious"}}
        v.handle_download(msg)
        self.assertNotIn("cookiesFile", msg["options"])



# yt-dlp's list of hashes for its release 2026.10.26 and the signature
# published with it (SHA2-256SUMS and SHA2-256SUMS.sig), in base64.
SUMS = base64.b64decode(
    "ZTUxZTY5ZTg5NDg5ZjE5OTUzMGYxM2QzMmE0MzQyZGEzZGRiMmNmMzQ4NDJmMzY0NjAzYTA2NmRiMDVhZmJmMyAgeXQtZGxwCmY1"
    "Mzg5ZDM2OThlY2RlNGVmMDZmNGU2YjFjZTAyOTRmZTlhYzEzOTYyMjhjODk5MGI4ZDM0MTZkNmQxNzdhN2QgIHl0LWRscC5leGUK"
    "MjFmOTQyZDI1OGQyNWNjNGU2MGI0OTgyYTI1YzQyMzQ2MGYwYmViYjgzNWYzOGU2ZGZkMWZjYjE0MDA4N2Y5NSAgeXQtZGxwLnRh"
    "ci5negowMDY2ZGJhYzNjMTI0MDI4ZTJkY2FlMmExOTdmY2NlZTMzY2Q5MWY0NTYzMTNkMjRmN2FmODlmZDU0NTkwZTk4ICB5dC1k"
    "bHBfYXJtNjQuZXhlCjc2N2JhOWRjZTcwNTJhYTE5NmY4YjEyNjUyZjQzM2Q3NmRlMTI4YmExNjg5NjZmYTg0YjYzOTRkNWU2YzY3"
    "OTUgIHl0LWRscF9saW51eApmMzQwNTM0MTUxMzZlNTUwNzNkZDY0YmE1MzI2ZDE2MWVjYzIzY2UwZTk4YzA4MWQ4NzUyODY3YjM3"
    "ODA5NDUwICB5dC1kbHBfbGludXguemlwCmU4N2U5NTMzZTg5ZmU1ODg5YWJhYTIxZjUxMTRkZmU3NzU2ZDZhYTYyMTliODM1NTFh"
    "ZGQwNGQ0OGIxOGU0ODMgIHl0LWRscF9saW51eF9hYXJjaDY0Cjc0NzA4ZTcwN2U4ZmE4MTc3YzgzNDdlNTgxNTIzMzdlZGYzMjAx"
    "NDljZDdiMjI1ZGVmZDQ1M2Y3Y2RlNDc4MjIgIHl0LWRscF9saW51eF9hYXJjaDY0LnppcAplYzgyOGMyNmM2ZGE3ODk4YjI3OWRh"
    "MmNhZDNkY2E0MzRlYmVjN2Y4ZjE4YWU3YjY0MjAwMjdmM2FhMDM3YmYyICB5dC1kbHBfbGludXhfYXJtdjdsLnppcAowZjkyMmMx"
    "NWNjYzBiODNlZWZhMWM4YmM5MTA0ZTQzNDMxOGM0YmYxNmU0MDhlMWVlOTNiNzc0NWE2ZWZlMGFhICB5dC1kbHBfbWFjb3MKMjBk"
    "OThmYTYwODk5OGVmZjg3ZDFkMzVhNmU5ZmI2NWU0Yjg3NDYzOWE2Y2M4OWFkZGMxOWRhM2JlY2RlM2VmMSAgeXQtZGxwX21hY29z"
    "LnppcAplOTdhNGRkOTE5MjIxZDIzM2U3NzIwZTE4ZmEzZjY2ZGI2MGZiZDFkOGMwODQ2YmY2ZGViOGU4OGUwNDQ3NWE4ICB5dC1k"
    "bHBfbXVzbGxpbnV4CmMzYTY3ZjdjMTRkNGNiZjg3NmU3ODAxMDM5MjM3ZmMxNmI5MjlhNjI5YzcyZjljNzg1ZWMzZmRjOGFhNDA3"
    "NDggIHl0LWRscF9tdXNsbGludXguemlwCmVhOTdiODU2NDY2N2YzY2FiYzMzNGMzMjE2NTI2ZGUzOWJjNjg0ZTk5ODE1ZWNmMDdi"
    "NjY0MmY0Y2JhOGFmNGQgIHl0LWRscF9tdXNsbGludXhfYWFyY2g2NAoxNjQ4YmVlYjdiMGM3OGI0NzE2NTQyNjI2OTcwNjZjMDE2"
    "NzgzZDMzODEzNjU5MzY3YTVjMjc0ODI4YmEzMjQwICB5dC1kbHBfbXVzbGxpbnV4X2FhcmNoNjQuemlwCmZkNTFiMjEyY2Y4Mzgw"
    "YzdhNTJlZTA4YzBkNmJlN2YzYzU5YjJmMmM4MzJlYWY3YjQ1YWNmYWU2ZWFiNTc0MTkgIHl0LWRscF93aW4uemlwCjVlYWE0YzYx"
    "ZjNjMDkxODlmM2E1NTFiZjE4NTVjMTNhYWQ2MWZiODY1Y2MzM2YwNjAxMmE2YzJkYmUyODdhNDUgIHl0LWRscF93aW5fYXJtNjQu"
    "emlwCmUyODk4YWZkNTFjMDI5ZDIzYzU4ZGU2MGNkODQ0NmIxMTBkZDNhYTEyMWIzZTQxNDliYWZjZWUzMzU2YzU5YzAgIHl0LWRs"
    "cF93aW5feDg2LnppcApjMDQwN2M2NjM2MWY1MGE5OWUxMDk0OWFlODgyZWEyYWQ3ZGU5MDg2Yjc1ZDIyNmQ4ZmQ4OGRhNGY3NDgy"
    "OGZhICB5dC1kbHBfeDg2LmV4ZQo="
)
SIG = base64.b64decode(
    "iQIzBAABCgAdFiEErAy75oSNaoc0ZK9OV89lkztadYEFAmrf0ykACgkQV89lkztadYFrgRAAi88f07ETAUGIzH/ifgZLMdYcQavM"
    "pBw5GsbCi4Os7K2+MJNZgJ1SpTYa/qQZ0GPS+RCsebOPcbByTAt9OSjnN7ZzJVPbl8B/FioDRWBond7Z3JvZojU28Xv6dd0YGv7s"
    "w0pNit1Rro+9qtxQ1ibiNlqZHyj8BHyANOvSNNRLJuVmDkXWirmQwAjHnTmnK3Qcg2dOmuQr5DX/XbeNqzxxcqphUO7upijylfOt"
    "VQyKoY91ze41k0XE4H1e+jdn8OuZEZhw2h/UEk9EX5ENn6jAqOPN3c0t33vUgZqYUliDnYogSC2ITb8tbsxdMRnQG5HouYLHVK56"
    "aPClkx5sm/891XpwYw2xF8RIqqDEt9yf+V0xbd2rJBOvjQmPMJ6iLUbaBI440VRaJDd5ZEkMAGd+O8xxMQ+xf/SvPpFM8ytAgxk+"
    "B76xTYv/2Z9FiMC08Au0iXkEaJ72ws/i0Ly55BvZ8bbON3yMrk64WG3JHoQo0xF+1K1YuWjpXxkesseLlj6fPcNlcAKjK2mzKV5E"
    "Qe+ZPdCzWy4+BM3tQybyrUkHYQkJnCUad1a2/ufpnZFy1sFm/SM+o71Sf3qLYFz/BP6RVSnChN5DvuxN+hPZfL4dqubxUIXZAAYx"
    "t1dss2NhqBc7BdhbetJwmt/foI8NLAiKYp6D5Rhv1zhdajQta+BlF78="
)


class Signature(unittest.TestCase):
    def test_yt_dlps_own_signature_is_good(self):
        # Signed on 26 October 2026.
        self.assertEqual(v.verify_signature(SUMS, SIG), 1793053481)
        self.assertEqual(v.listed_sha256(SUMS, "yt-dlp"), "e51e69e89489f199530f13d32a4342da3ddb2cf34842f364603a066db05afbf3")

    def test_a_changed_list_is_refused(self):
        changed = SUMS.replace(b"e51e69e8", b"e51e69e9")
        self.assertNotEqual(changed, SUMS)
        for data in [changed, SUMS + b"\n", SUMS[:-1], b""]:
            with self.subTest(data=data[:20]), self.assertRaises(ValueError):
                v.verify_signature(data, SIG)

    def test_a_changed_signature_is_refused(self):
        # The signer's key ID sits in the part of an OpenPGP signature that
        # isn't signed (it's only a hint for finding the key): skipped here.
        hashed_end = 3 + 6 + int.from_bytes(SIG[7:9], "big")
        unsigned = range(hashed_end + 2, hashed_end + 2 + int.from_bytes(SIG[hashed_end:hashed_end + 2], "big"))
        for at in range(len(SIG)):
            if at in unsigned:
                continue
            changed = SIG[:at] + bytes([SIG[at] ^ 1]) + SIG[at + 1:]
            with self.subTest(at=at), self.assertRaises(ValueError):
                v.verify_signature(SUMS, changed)
        for sig in [b"", b"\x89", SIG[:40], SIG + b"\x00", SIG + SIG, b"\x00" * len(SIG)]:
            with self.subTest(sig=sig[:8]), self.assertRaises(ValueError):
                v.verify_signature(SUMS, sig)

    def test_a_signature_by_another_key_is_refused(self):
        real = v.YTDLP_KEY_N
        try:
            v.YTDLP_KEY_N = real + 2
            with self.assertRaises(ValueError):
                v.verify_signature(SUMS, SIG)
        finally:
            v.YTDLP_KEY_N = real

    def test_only_the_named_file_is_looked_up(self):
        sums = b"aa  yt-dlp\n" + b"1" * 64 + b"  yt-dlp.exe\n" + b"2" * 64 + b" *yt-dlp\n"
        self.assertEqual(v.listed_sha256(sums, "yt-dlp"), "2" * 64)
        with self.assertRaises(ValueError):
            v.listed_sha256(sums, "yt-dlp_linux")


class Install(unittest.TestCase):
    """Fetching yt-dlp, with the network stood in for."""

    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.saved = (v.DATA_DIR, v.OWN_YTDLP, v.UPDATE_STAMP, v.SIGNED_STAMP, v.fetch, v.run_capture)
        v.DATA_DIR = self.dir
        v.OWN_YTDLP = os.path.join(self.dir, "yt-dlp")
        v.UPDATE_STAMP = os.path.join(self.dir, "last-update-check")
        v.SIGNED_STAMP = os.path.join(self.dir, "yt-dlp-signed")
        self.ran = []
        v.run_capture = lambda cmd, timeout=60, route=None: (self.ran.append(cmd), (0, "test", ""))[1]

    def tearDown(self):
        v.DATA_DIR, v.OWN_YTDLP, v.UPDATE_STAMP, v.SIGNED_STAMP, v.fetch, v.run_capture = self.saved
        shutil.rmtree(self.dir)

    def serve(self, binary, sums=SUMS, sig=SIG):
        files = {"SHA2-256SUMS": sums, "SHA2-256SUMS.sig": sig, "yt-dlp": binary}
        v.fetch = lambda url, limit, route=None: files[url.rsplit("/", 1)[1]]

    def test_a_download_not_in_the_signed_list_is_never_kept_or_run(self):
        self.serve(b"#!/bin/sh\necho not yt-dlp\n")
        ok, message = v.install_ytdlp()
        self.assertFalse(ok)
        self.assertIn("doesn't match", message)
        self.assertEqual(os.listdir(self.dir), [])
        self.assertEqual(self.ran, [])

    def test_an_unsigned_list_is_refused_before_anything_else_is_fetched(self):
        binary = b"#!/bin/sh\n"
        sums = hashlib.sha256(binary).hexdigest().encode() + b"  yt-dlp\n"
        self.serve(binary, sums=sums)
        asked = []
        files = v.fetch
        v.fetch = lambda url, limit, route=None: (asked.append(url.rsplit("/", 1)[1]), files(url, limit, route))[1]
        ok, _ = v.install_ytdlp()
        self.assertFalse(ok)
        self.assertEqual(asked, ["SHA2-256SUMS", "SHA2-256SUMS.sig"])
        self.assertEqual(os.listdir(self.dir), [])
        self.assertEqual(self.ran, [])

    def test_an_older_release_than_the_one_seen_is_refused(self):
        with open(v.SIGNED_STAMP, "w") as f:
            f.write(str(1793053481 + 1))
        self.serve(b"x")
        ok, message = v.install_ytdlp()
        self.assertFalse(ok)
        self.assertIn("older", message)



class NeedsLogin(unittest.TestCase):
    def test_yt_dlps_words(self):
        for err in ["ERROR: [youtube] abc: Sign in to confirm you're not a bot. Use --cookies-from-browser or --cookies",
                    "ERROR: [youtube] abc: Sign in to confirm your age. This video may be inappropriate",
                    "ERROR: [youtube] abc: Join this channel to get access to members-only content",
                    "ERROR: [youtube] abc: Private video. Sign in if you've been granted access to this video"]:
            self.assertTrue(v.NEEDS_LOGIN.search(err), err)

    def test_not_for_any_page(self):
        for err in ["ERROR: unable to download video data: HTTP Error 403: Forbidden",
                    "ERROR: [generic] Please log in to continue",
                    "ERROR: Unsupported URL: https://example.com/login"]:
            self.assertFalse(v.NEEDS_LOGIN.search(err), err)


class OpenShowsFolders(unittest.TestCase):
    def test_only_folders(self):
        d = tempfile.mkdtemp()
        try:
            f = os.path.join(d, "clip.mp4")
            open(f, "w").close()
            self.assertEqual(v.folder_to_show(f), os.path.realpath(d))
            self.assertEqual(v.folder_to_show(d), os.path.realpath(d))
            evil = os.path.join(d, "run.desktop")
            open(evil, "w").close()
            self.assertEqual(v.folder_to_show(evil), os.path.realpath(d))
            self.assertIsNone(v.folder_to_show("/no/such/place/x"))
        finally:
            shutil.rmtree(d)

class Route(unittest.TestCase):
    """Everything the helper fetches goes the way Wisp's pages go, and nowhere
    when Wisp can't tell which way that is."""

    def test_routes_read(self):
        self.assertIsNone(v.route_of({}))
        self.assertEqual(v.route_of({"route": "direct"}), "direct")
        self.assertEqual(v.route_of({"route": "socks5h://127.0.0.1:9050"}), "socks5h://127.0.0.1:9050")
        self.assertEqual(v.route_of({"route": "http://u:p@[::1]:8080/"}), "http://u:p@[::1]:8080")
        for bad in ["blocked", "", None, 5, "socks5://127.0.0.1:9050", "ftp://x:1", "http://x", "http://x:1/a", "http://x:1 --exec"]:
            with self.subTest(route=bad):
                self.assertEqual(v.route_of({"route": bad}), v.BLOCKED)

    def test_ytdlp_gets_the_route(self):
        self.assertEqual(v.ytdlp_proxy_args(None), [])
        self.assertEqual(v.ytdlp_proxy_args("direct"), ["--proxy", ""])
        self.assertEqual(v.ytdlp_proxy_args("socks5h://127.0.0.1:9050"), ["--proxy", "socks5h://127.0.0.1:9050"])
        with self.assertRaises(v.RouteError):
            v.ytdlp_proxy_args(v.BLOCKED)
        with self.assertRaises(v.RouteError):
            v.opener_for(v.BLOCKED)

    def test_environment_proxies_are_replaced(self):
        old = dict(os.environ)
        try:
            os.environ["HTTPS_PROXY"] = "http://elsewhere:1"
            os.environ["all_proxy"] = "socks5://elsewhere:2"
            env = v.env_with_paths("direct")
            self.assertFalse([k for k in env if k.lower().endswith("_proxy")])
            env = v.env_with_paths("socks5h://127.0.0.1:9050")
            self.assertEqual(env["HTTPS_PROXY"], "socks5h://127.0.0.1:9050")
            self.assertEqual(env["all_proxy"], "socks5h://127.0.0.1:9050")
            self.assertEqual(v.env_with_paths(None)["HTTPS_PROXY"], "http://elsewhere:1")
        finally:
            os.environ.clear()
            os.environ.update(old)

    def test_a_blocked_route_downloads_nothing(self):
        sent = []
        old = v.send, v.find_ytdlp
        v.send, v.find_ytdlp = sent.append, lambda *_: ["yt-dlp"]
        try:
            v.handle_download({"id": "1", "url": "https://example.com/v", "route": "blocked", "options": {"outputDir": tempfile.mkdtemp()}})
            v.handle_update({"route": "blocked"})
        finally:
            v.send, v.find_ytdlp = old
        self.assertEqual(sent[0]["state"], "error")
        self.assertIn("isn't going online", sent[0]["error"])
        self.assertFalse(sent[1]["ok"])

    def test_fetches_go_through_a_socks_proxy_by_name(self):
        import socket
        import threading
        asked = []
        srv = socket.socket()
        srv.bind(("127.0.0.1", 0))
        srv.listen(1)

        def proxy():
            c, _ = srv.accept()
            with c:
                assert c.recv(3) == b"\x05\x01\x00"
                c.sendall(b"\x05\x00")
                head = v.recv_exact(c, 5)
                name = v.recv_exact(c, head[4])
                port = int.from_bytes(v.recv_exact(c, 2), "big")
                asked.append((head[3], name.decode(), port))
                c.sendall(b"\x05\x00\x00\x01" + bytes(6))
                req = b""
                while b"\r\n\r\n" not in req:
                    req += c.recv(4096)
                c.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello")

        t = threading.Thread(target=proxy, daemon=True)
        t.start()
        route = "socks5h://127.0.0.1:%d" % srv.getsockname()[1]
        data = v.fetch("http://someplace.onion/x", 100, route)
        t.join(5)
        srv.close()
        self.assertEqual(data, b"hello")
        # The name went to the proxy (type 3), never looked up here.
        self.assertEqual(asked, [(3, "someplace.onion", 80)])


class FilesDontSayWhereFrom(unittest.TestCase):
    def test_no_video_id_in_names(self):
        self.assertNotIn("%(id", v.DEFAULT_TEMPLATE)
        self.assertNotIn("%(id", v.SECOND_TEMPLATE)
        out = tempfile.mkdtemp()
        try:
            for old in v.OLD_DEFAULT_TEMPLATES:
                cmd, _ = v.build_download_cmd(["yt-dlp"], {"url": "https://example.com/v", "options": {"outputDir": out, "filenameTemplate": old}})
                self.assertEqual(cmd[cmd.index("-o") + 1], v.DEFAULT_TEMPLATE)
        finally:
            shutil.rmtree(out)

    def test_origin_attributes_are_removed(self):
        folder = tempfile.mkdtemp(dir=os.path.dirname(os.path.abspath(__file__)))
        path = os.path.join(folder, "v.mp4")
        try:
            open(path, "wb").close()
            try:
                os.setxattr(path, "user.xdg.origin.url", b"https://example.com/watch?v=abc")
                os.setxattr(path, "user.keep", b"1")
            except OSError:
                self.skipTest("no user attributes on this file system")
            v.strip_origin(path)
            self.assertEqual(os.listxattr(path), ["user.keep"])
        finally:
            shutil.rmtree(folder)


class JsRuntimes(unittest.TestCase):
    """YouTube's challenges need a JS runtime yt-dlp supports: a Node.js
    older than 22 is skipped, and every other one installed is handed over,
    best first."""

    def runtimes(self, versions):
        d = tempfile.mkdtemp()
        for name, version in versions.items():
            path = os.path.join(d, name)
            with open(path, "w") as f:
                f.write(f"#!/bin/sh\necho {version}\n")
            os.chmod(path, 0o755)
        saved = (v.EXTRA_PATHS, os.environ.get("PATH", ""))
        v.EXTRA_PATHS, os.environ["PATH"] = [d], ""
        try:
            return [name for name, _ in v.find_js_runtimes()]
        finally:
            v.EXTRA_PATHS, os.environ["PATH"] = saved
            shutil.rmtree(d)

    def test_old_node_is_skipped(self):
        self.assertEqual(self.runtimes({"node": "v20.19.2", "bun": "1.4.4"}), ["bun"])
        self.assertEqual(self.runtimes({"node": "v20.19.2"}), [])

    def test_best_first(self):
        self.assertEqual(self.runtimes({"node": "v22.3.0", "bun": "1.3.0", "deno": "deno 2.5.0"}), ["deno", "node", "bun"])
        self.assertEqual(self.runtimes({"qjs": "2025-04-26", "bun": "1.3.0"}), ["quickjs", "bun"])


if __name__ == "__main__":
    unittest.main()
