# FlowTransfer integration protocol

FlowTransfer exposes one request type over three transports. All three end up in
the same handler, so behaviour is identical regardless of how a request arrives.

## Request object

```json
{
  "action": "add",                 // add | show | ping | pause-all | resume-all
  "url": "https://example.com/file.iso",
  "filename": "arch.iso",          // optional
  "dir": "/home/me/Downloads",     // optional, defaults to the configured folder
  "referrer": "https://example.com/",
  "cookies": "session=abc",        // sent as a Cookie header
  "user_agent": "Mozilla/5.0 …",   // optional
  "headers": {"Authorization": "Bearer …"},
  "mode": "auto",                  // auto | http | media | local
  "checksum": "sha256:…",          // optional, verified after download
  "proxy": "socks5h://127.0.0.1:1080",
  "interactive": false,            // true = open the Add dialog pre-filled
  "title": "Page title"            // optional hint
}
```

Response (always exactly one line of JSON):

```json
{"ok": true, "id": "3f1c…"}           // job id
{"ok": false, "error": "missing url"}
{"ok": true, "version": "0.1.0"}      // for "ping"
```

## 1. URL scheme (zero setup)

The desktop entry registers `x-scheme-handler/flowtransfer`. Any application or
web page can therefore open:

```
flowtransfer://add?url=https%3A%2F%2Fexample.com%2Ffile.iso&filename=file.iso&interactive=1
```

Query parameters map 1:1 to the request fields above. The command line works the
same way and also accepts bare URLs and local paths:

```sh
flowtransfer https://example.com/file.iso
flowtransfer flowtransfer://add?url=...&mode=media
xdg-open "flowtransfer://add?url=https%3A%2F%2Fyoutu.be%2Fabc"
```

GApplication guarantees a single instance, so these are forwarded to the running
window over D-Bus.

## 2. Unix socket (scripts, other apps)

Path: `$XDG_RUNTIME_DIR/flowtransfer.sock` (mode 0600). Newline-delimited JSON,
one response per request, connection may stay open for multiple requests.

```sh
printf '%s\n' '{"action":"add","url":"https://example.com/f.zip"}' | nc -U "$XDG_RUNTIME_DIR/flowtransfer.sock"
# or
flowtransfer --send https://example.com/f.zip --filename f.zip
```

Python example:

```python
import json, os, socket
s = socket.socket(socket.AF_UNIX); s.connect(os.environ["XDG_RUNTIME_DIR"] + "/flowtransfer.sock")
s.sendall((json.dumps({"action": "add", "url": "https://example.com/f.zip"}) + "\n").encode())
print(s.makefile().readline())
```

## 3. Browser native messaging (WebExtension)

`flowtransfer --native-messaging` implements the Chrome/Firefox native messaging
framing (4-byte little-endian length + JSON) on stdin/stdout and forwards each
message to the socket, launching the app if it is not running.

The package installs the host manifest `io.github.flowtransfer.host.json` into:

* Firefox: `/usr/lib/mozilla/native-messaging-hosts/`
* Chromium: `/etc/chromium/native-messaging-hosts/`
  (Chrome / Brave / Edge use `/etc/opt/chrome/…`, `/etc/brave/…` — copy as needed)

Add your extension id to `allowed_extensions` / `allowed_origins` in the manifest.

A minimal reference extension lives in `browser-extension/webextension/`. It adds a
context-menu entry "Download with FlowTransfer" for links, media and pages, and an
optional interception of the browser's download events. Load it unpacked via
`about:debugging` (Firefox) or `chrome://extensions` (Chromium).

Message flow from the extension:

```js
const port = browser.runtime.connectNative("io.github.flowtransfer.host");
port.postMessage({ action: "add", url, referrer: tab.url, cookies });
port.onMessage.addListener(resp => console.log(resp));
```

## Security notes

* The socket is owned by the user and not reachable from the network.
* Native messaging is limited to extensions listed in the host manifest.
* Cookies/headers are only ever sent to the origin being downloaded.
* Clipboard detection is off by default and reads the clipboard only when the
  FlowTransfer window gains focus; content never leaves the machine.
