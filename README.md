# Okapi Print

A ZPL bridge to the browser: a small local service that lets web pages send ZPL to a
label printer on this computer and read its answers, over `http://127.0.0.1:9100` and
`https://127.0.0.1:9101`.

It is written from scratch and is wire compatible with Zebra Browser Print, so web
apps built for that service keep working unchanged, on hardware the original does not
ship for.

Not affiliated with or endorsed by Zebra Technologies.

## Status

The service answers every endpoint, converts images, and lists, writes to and reads
from Zebra printers attached by USB. Against the printer the recordings were made
with, it passes all 36 recorded cases with printer answers compared by value. Network
and Bluetooth printers are not supported yet.

USB has been run on macOS on Apple silicon and on Windows 11 on x86-64, each with one
printer. The Linux code path compiles but has not been run, and neither has Windows on
Arm.

```bash
cargo run -p okapi-print -- --http-port 19100 --https-port 19101 --allow-origin https://app.example.com
```

Without the port options it uses 9100 and 9101, the ports the reference service uses,
so the two cannot run at the same time.

To see which printers the service can reach, and to ask each for its status (this
prints nothing):

```bash
cargo run -q -p okapi-print --example usb_probe -- --status
```

### The desktop app

`okapi-print-app` is the same service with an icon in the menu bar or system
tray and a settings window. It takes the same options as the command-line program,
plus `--show-settings` to open the window at start.

- The tray menu shows whether the service is running and which printers it sees, and
  opens the settings window.
- The settings window lists the allowed and blocked websites. Each can be moved to the
  other list or removed, which makes the service ask about it again, and a website can
  be allowed by typing its address. It also chooses which printer a website gets when
  it asks for the default one; that choice is saved in `settings.json` in the data
  directory (a file that cannot be read counts as no choice) and falls back to the first printer found while the chosen one is
  unplugged.
- Closing the window leaves the app running; Quit in the tray menu stops it.
- "Start at login" is in the settings window only and is off until it is turned on. It
  is saved for the current user only and points at wherever the app is at that moment,
  so turn it off and on again after moving the app.
- If another program holds the ports the app says so and offers to try again.

The settings window shows a page built into the program. It cannot be sent to any
other address, and it loads nothing from the network.

On macOS, build an application bundle with:

```bash
packaging/macos/bundle.sh
```

The bundle lands in `target/bundle`. It is not signed with a developer identity, so it
opens on the Mac that built it and other Macs warn about it.

The app has been run on macOS on Apple silicon and on Windows 11 on x86-64. It builds
for Linux, where it has not been run. On Linux it needs GTK 3, WebKitGTK 4.1, libayatana-appindicator
and libxdo; on Windows it needs the WebView2 runtime that ships with Windows 11.

The icon is the project's own drawing. `crates/app/assets/make_icons.py` holds its shapes and
writes every image the app uses, plus `icon.svg`.

### Building on Windows

Building needs the Visual Studio Build Tools with the C++ workload, which includes the
CMake that the TLS library uses. Without NASM installed, set
`AWS_LC_SYS_PREBUILT_NASM=1` to use the assembled files that come with that library.
The programs carry the C runtime and the WebView2 loader inside them, so there is
nothing to ship beside them.

### USB printers, as observed

- A printer is listed if its USB vendor is Zebra and it has a printer-class interface.
- Its identifier is `usb#vid_<vendor>&pid_<product>#<serial>#bus_<bus>#addr_<address>#model_<product name>`,
  with the bus and address as three decimal digits. The address changes when the
  printer is unplugged and plugged in again, so the identifier does too.
- Its name is the product name without a leading `ZTC `, followed by the serial number
  in brackets. The manufacturer is the printer's own USB manufacturer text.
- A read returns at most 1024 bytes of what the printer has sent, and nothing if it
  sends nothing within a quarter of a second.
- The printer is opened for each write or read and closed afterwards.
- On Windows the printer stays with the system's own USB printer driver, and data goes
  through the interface that driver offers. No driver has to be replaced, and the
  normal print queue keeps working. Windows does not report the manufacturer text or
  a bus number, so those are empty and zero there.
- One request talks to a printer at a time; others wait their turn for up to 15
  seconds and then fail. A write is cut off after 30 seconds, in which case the
  printer may have received part of the data.

### Where it differs from the reference service, on purpose

- It listens on this computer only. The reference service listens on every network
  interface.
- The first time a website calls, the request is held while a dialog asks whether to
  allow it, as the reference service does. Here both answers are saved, in
  `websites.json` in the data directory. The file is read at start-up; to be asked
  about a site again, remove it in the desktop app's settings window, or stop the
  service and delete its line. `--allow-origin` allows a
  site for one run without asking, and `--no-prompt` refuses every site that is
  neither named nor saved as allowed.
- A web page cannot flood the user with dialogs. The dialog blocks by default, so a
  stray Return cannot allow a site, and on Windows Allow only works once the dialog has
  been up for a second. One dialog is open at a time and there is no
  queue: meanwhile every other unknown site gets `403`. A dialog nobody answers closes
  after 30 seconds, and that site is not asked about again for five minutes. After a
  dialog that was refused or ignored, no dialog is shown for 30 seconds, doubling each
  time in a row up to about an hour, until a site is allowed.
- At most eight requests wait for the answer, for at most 40 seconds each; others get
  `403` at once.
- Only a plain `http` or `https` address is put to the user. Anything else in `Origin`
  (`null`, a browser extension, an address with a path) is refused with `403`, as are
  requests a browser marks as coming from another site without naming it (an image
  tag, for example). The browser's preflight waits for the same answer; the reference
  service answers it for any site.
- The dialog exists on macOS and Windows. On other systems sites are allowed in the
  desktop app's settings window or with `--allow-origin`.
- On Windows it does not start while another program has one of its ports on every
  network interface. Windows itself would allow it, and cut the other program off.
- A request whose `Host` header does not name this computer is refused with `403`.
  This stops a website from reaching the service by pointing its own domain at
  127.0.0.1.
- Uploads over about 2 MB are refused with `413`, and an upload that takes longer than
  15 seconds with `408`.
- At most 64 connections are served at once, and a connection is closed after about a
  minute, so a web page cannot keep others out by holding connections open.
- Images larger than 4096 pixels on a side or four million pixels in all are refused,
  and two images are converted at a time; a request that waits more than ten seconds
  for its turn gets `503`.
- A damaged certificate or key is replaced at start-up, after which the browser has to
  be told to trust the new one.
- The HTTPS certificate is marked for TLS server use and is valid for 825 days in all,
  which macOS and iOS require before they accept a certificate the user has trusted. A
  stored certificate without that mark is replaced at start-up as well.
- The reference client only uses the HTTPS port in Safari. Other browsers call the HTTP
  port even from an HTTPS page.
- `write` with a `url` instead of data is refused. Fetching an address chosen by a web
  page would let that page reach anything this computer can.
- PDF conversion is not offered. The reference service requires a paid key for it.
- Conversion only supports the `return` action so far, and ignores resize options.
- CPCL output for images that are not pure black and white uses the same dithering as
  ZPL. The reference service converts those differently for CPCL, in a way not yet
  worked out.
- Images whose width leaves a remainder of 56 to 63 when divided by 64 convert to CPCL
  here. Widths 63 and 127 were tried on the reference service and it fails on both
  with a `500`.

### Image conversion, as observed

- Colour pixels become brightness with integer weights 30, 59 and 11 for red, green
  and blue, divided by 100. Transparency is ignored.
- Grey-only images are first brightened with the sRGB transfer curve, so mid-grey
  prints much lighter than the same grey stored as colour.
- Dithering is Floyd-Steinberg, left to right on every row, with each share of the
  error truncated toward zero. A pixel is white at 128 or above.
- ZPL output is `^GFA` with uncompressed base64 data and a CRC-16/XMODEM of the base64
  text, in lower-case hex without leading zeros. Asking for KPL returns the same.
- CPCL output wraps a one-bit PCX file whose rows are padded to whole 64-pixel blocks
  plus one block, with every run written as a count and a value. The reference service
  returns those bytes inside a JSON string, which destroys every byte that is not
  valid UTF-8; that is reproduced, so the returned CPCL is not printable as it stands.
- The gamma and dithering rules were only checked with PNG input.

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
cargo run -q -p conformance -- check
```

```bash
cargo run -q -p conformance -- check --no-hardware --http http://127.0.0.1:19100 --https https://127.0.0.1:19101
```

To run that against this service, start it with
`--allow-origin https://conformance-probe.invalid`: the recorded preflight case claims
to come from that site, and this service only answers preflights from allowed sites.

```bash
cargo run -q -p conformance -- capture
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
- The recordings name macOS as the platform. The comparison expects the name of the
  system it runs on instead, and the matching length.
- `--no-hardware` leaves out every case whose answer depends on a printer.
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
- `POST /convert/scan`, the `store` and `print` actions, resize and fit options, and
  image formats other than PNG.
- Large payloads and the documented 2 MB upload limit.
- TLS details beyond one request succeeding.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for
inclusion in this project by you, as defined in the Apache-2.0 license, shall be dual
licensed as above, without any additional terms or conditions.
