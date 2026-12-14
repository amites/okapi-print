# label-print-bridge

A from-scratch, native replacement for the local service that lets web pages talk to
label printers over `http://127.0.0.1:9100` and `https://127.0.0.1:9101`. The goal is
wire compatibility with Zebra Browser Print, so existing web apps keep working
unchanged, on hardware the original does not ship for.

Not affiliated with or endorsed by Zebra Technologies.

## Status

Only the conformance suite exists so far. The service itself is not written yet.

## Clean-room rule

Everything here is derived from three sources only:

1. the vendor's published browser client and its documentation,
2. the vendor's user guide,
3. HTTP traffic observed against a running copy of the service.

Do not decompile, disassemble or copy the vendor's program, and do not add any of its
files (jars, scripts, icons, documents) to this repository.

## Conformance suite

`crates/conformance` records how a running service answers a fixed list of requests and
replays that list against any other implementation.

```bash
cargo run -q -- check
```

```bash
cargo run -q -- check --http http://127.0.0.1:19100 --https https://127.0.0.1:19101
```

```bash
cargo run -q -- capture
```

- `capture` writes scrubbed fixtures to `fixtures/reference` and untouched copies to
  `local_captures/reference`, which is ignored by git. Printer serial numbers, USB bus
  positions and dates are replaced with placeholders before a fixture is written.
- `capture` writes nothing if a request fails, if the printer never answers the status
  query, or if a serial number would survive scrubbing. Scrubbing only knows USB device
  identifiers so far.
- `check` exits non-zero if any case differs, has no fixture, or cannot be completed, and
  if a fixture exists that no case replays. One failed request does not stop the rest.
- Cases tagged `hardware` need a printer. Their bodies are compared by shape (same JSON
  keys and value types, same text layout), because the values depend on the printer
  attached. `--exact-hardware` compares them by value; use it with the printer the
  fixtures were recorded from.
- The case tagged `timing` reads the printer's answer to the status query. A printer
  answers some time after the write returns, so a read can come back empty and the
  answer can arrive in a later one, sometimes twice. The suite retries the read, sends
  the query once more if nothing arrives, and accepts the complete answer one or more
  times. This case is always compared by layout, even with `--exact-hardware`.
- The only thing ever written to a real printer is `~HS`, a status query that prints
  nothing. Conversion cases never name a device, so the service has nowhere to print.
- `--include-origin-prompt` adds the case where an unapproved website asks for the
  device list. The reference service answers by showing an approval dialog and holding
  the request, so someone has to be at the screen.

### What the reference service does

Recorded from version 1.3.2.489 on macOS:

| Request | Response |
| --- | --- |
| `GET /available` | `200`, JSON object of device lists keyed by device type |
| `GET /default` | `200`, plain-text description of the default device |
| `GET /default?type=printer` | `200`, the default printer as JSON; `{}` for an unknown type |
| `GET /config` | `200`, version, API level, platform and supported conversions |
| `POST /write` | `200` with `{}`; `500` with a plain-text reason on failure |
| `POST /read` | `200` with up to 1024 of the printer's raw bytes, empty when nothing is waiting |
| `POST /convert` | `200` with `{width, height, data, fileName}`; `500` for PDF without a key |
| `OPTIONS /write` | `200` with permissive CORS and private-network headers, body `null` |
| anything else | `404`, body `Not Found` |

Quirks an implementation has to reproduce to pass:

- Successful `GET` and `convert` responses carry `Content-Type` twice: `text/html` first
  (`text/html; charset=UTF-8` for CPCL output), then the real type. Successful `write` and `read` responses carry only `text/html`;
  errors and `404` carry only `text/plain`.
- Every status line ends with a space after the reason phrase.
- Without an `Origin` header, `Access-Control-Allow-Origin` is the literal `null`. A
  `404` has no such header at all.
- Errors are `500` with `Content-Type: text/plain`, including for malformed requests. The
  body is a short reason or empty.
- A device the service did not list itself is refused with `Unauthorized device detected`.
- A read returns what has arrived so far and does not wait for the printer, so clients
  have to poll.
- Converting a format the service does not list returns `200` with zero width and height
  and `null` data, not an error.

### Not covered yet

- Responses to a website the user has approved (needs someone to approve one).
- The approval dialog's allow and deny paths.
- Network and Bluetooth printers, and more than one printer attached at once.
- `POST /convert/scan`, the `store` and `print` actions, resize and fit options, KPL
  output, and image formats other than PNG.
- Large payloads and the documented 2 MB upload limit.
- TLS details beyond one request succeeding.
