# Automated KYC

Run these commands from `lr_engine`. The model tests use fictional text and blank images. They need no applicant data or database connection.

```sh
bash scripts/kyc_models.sh
export KYC_MODEL_DIR="$PWD/target/kyc-models"
cargo test --locked -p lr_kyc_engine -- --include-ignored
```

On macOS the engine runs these models on the CPU, as production does. ONNX Runtime would otherwise pick CoreML, which misreads the text of photos that production reads correctly.

## Checking photos offline

With the model directory exported, run the following from `lr_engine`. The inspector calls exactly the same Rust scan as the API. It runs without the database, a wallet, or a network verifier. It prints input position, document type and outcome, with field labels on rejection. Use paths outside the working tree for private photos.

```sh
cargo run --locked -p lr_kyc_engine --example inspect -- /path/to/images/*
cargo run --locked -p lr_kyc_engine --example inspect -- --same-holder /path/to/related/*
cargo run --locked -p lr_kyc_engine --example inspect -- --expect-rejection /path/to/negative/*
cargo run --locked -p lr_kyc_engine --example inspect -- --camera-check /path/to/clear-card.jpg
```

The first command reports outcomes. The second requires extraction for all images and compares given names, surname and birth date against the first document. For matching document types it also compares the document number, middle name and expiry. Put the printed ePhilID first when comparing it with a digital copy. The third command fails if any image advances past the document scan.

The camera check uses a clear landscape scan as a reference. For each input
it creates 15 views in memory with different sizes, blur, lighting, color cast
and margins. It reports exact matches, differing results and rejections.
It fails if the reference is unreadable, any accepted view differs or no
view matches. Check the reference against the actual card separately.
Repeated readings can agree on the same error.

### Supported layouts and limits

- Philippine National ID and digital National ID use the printed PCN, labeled names and date of birth. The short digital ID code does not replace the PCN. The middle name may be blank only when its label was read with nothing printed below it. Otherwise the scan asks for a new photo.
- Printed ePhilID uses the observed `PH1:` QR format. The server reads the birth date from the QR and checks the printed names and PCN. The text reader has no Ñ and reads N, so only for this check the two count as the same letter. Missing or unreadable codes, conflicting fields and unsupported encodings stop the scan. Fill the frame with only the half that has the photo, names and QR code, and keep the QR fully visible. If the code can't be read at the usual sizes, two more passes use enlarged copies. No QR link is opened.
- For offline PH1 signature checks, pin the issuer’s Ed25519 public key on the server with `KYC_EPHILID_PUBLIC_KEY`. Use an authenticated issuer channel and confirm the key covers the supported PH1 profile. Never use a key from a QR code or substitute an application signing key. The scanner verifies the original COSE payload using [RFC 9052 §4.4](https://www.rfc-editor.org/rfc/rfc9052.html#section-4.4) and rejects invalid signatures. An absent key allows provisional extraction only. A signature alone cannot bind the printed photograph to the holder. The offline inspector reads the same optional variable from its process environment.
- Passport scans support the `P<PHL` and `PPPHL` prefixes. Both complete TD3 rows must be read with valid checks. In the lower row, a letter O counts as zero only in positions that must hold a digit, and every check digit must still match. A cover or a reduced image of the whole booklet often lacks enough detail. Use the photo page.
- Driver’s licenses use the name, license number, birth and expiry labels. A placeholder date is a rejection. So is a numeric date with a missing digit, such as `2030/05/4`.
- Use a single ID in JPEG, PNG or WebP, at least 600 pixels wide and 300 high after orientation, up to 8 MiB, 16 megapixels and 6000 pixels a side. A photo with more pixels is refused as `too_large`. The API refuses a larger file before the scan. If no known ID is found, the server also tries the photo on its sides and upside down. The encrypted receipt keeps the turn for the face comparison. A smaller image can yield diagnostic labels without being eligible to advance.

`POST /kyc/scan` returns HTTP 422 for an unsuccessful document check. The structured response contains `code`, `id_type`, `message` and `fields_read`. Field labels indicate what was read, without returning partial identity values. Failed attempts count against the rate limit. A successful scan includes `paper_ephilid` for display, and a server receipt bound to the original image.

Each refused scan also writes an `ID scan refused` line to the server log with `reason` and `id_type`. Never add a name, number, date, account or attempt to that line.

### Camera and upload handling

Use a plain, contrasting background and keep all four corners in view.
The browser samples a small preview for focus, glare, light, motion and
framing. It checks two text areas, using the lower name rows when it
detects a dense upper QR code. Both areas must be in focus. After two
steady frames it keeps the sharpest of the next four.
**Capture now** takes the current frame when the outline is hard to detect.
The preview is local. **Continue** sends the selected full photo for scanning.
The browser reduces an uploaded photo of up to 40 MB that is over the server's
limits to an upright JPEG with a long side of at most 4000 pixels. A photo
within the limits is sent unchanged. `signed` mode always sends the original
file, up to 8 MB, because the trusted app hashes it.
Run `npm run test:document` and `npm run test:liveness` from `lr_frontend`.

The server treats uploaded and camera photos identically.
For missing fields or an unreadable paper QR,
the server may detect four edges and try one perspective-corrected view.
This needs a roughly centered ID with visible boundaries, at
least 600 × 300 pixels on average across opposite edges. The corrected
image stays in memory. A readable conflicting field, extra QR, expired
document, invalid signature or failed passport checksum stops the retry.
The server still checks for a single portrait in the full scene. When using
perspective correction it also requires the facial landmarks inside the
detected document.

The Rust engine uses separate templates for digital National ID, physical
PhilID, paper ePhilID, driver's license and passport data pages. For missing
fields it can read focused crops from the original or corrected photo. Each
crop gets a normal pass and a second pass with local lighting correction
and a different detector size. Printed names and dates require labels.
Passport recovery requires the same two complete 44-character rows in both
passes, with valid checksums.

The normal confidence minimum remains 0.82. Missing values need two
matching reads at 0.90 or higher. Digital National ID fields also get
cross-checked when the full-image passes lack agreement. This can recover
an omitted middle name or request a retake after a previously successful
scan. Extra OCR takes longer on uncertain images. The templates and
lighting correction use the existing self-hosted models.

The receipt and subsequent face comparison use the same original photo.
Camera hints are advisory. They cannot establish document authenticity,
physical camera provenance, liveness or account eligibility.

### Paper ePhilID name recovery

The engine first reads the original and contrast-enhanced views at the usual
960-pixel detector size. A successful scan stops there. If one printed name field
is uncertain, both initial PCN readings must agree with the QR. A conflicting
name can only trigger recovery when one reading scores below 0.90 and the
stronger one scores at least 0.90 and matches the QR.

The engine retries once with an 832-pixel detector grid. Each new view must
locate the disputed field under its label, score at least 0.90 for that field
and independently pass the full print-to-QR checks. Both extracted identities
must match. If a printed name is still missing, a final focused retry
requires both original PCNs to match the QR, only one uncertain name and
two matching crop reads of that name at 0.90 or higher. The printed fields
must agree with the QR. The 0.90 cutoff is an OCR heuristic that needs wider
testing. The portrait check, signature policy and wallet enrollment flow still
use the original evidence. No QR value substitutes for an unreadable printed name.

## Running local checks

For trusted enrollment, apply private migration `058_credit_identity.sql` and follow the [Testnet worker guide](../scripts/CREDIT_IDENTITY.md). The following settings cover local checks.

The backend reads `.env` at startup. It needs `DATABASE_URL` and the private migrations through `057_automated_kyc.sql`. Use the full frontend for `/verification`. The [API image](../scripts/CREDIT_IDENTITY.md#cloud-run-images) fetches all seven checksum-verified files in a clean build stage and packages them under `/app/target/kyc-models`. The local `target` directory stays outside the build context.

| Server setting | Purpose |
| --- | --- |
| `KYC_MODEL_DIR` | Set to `./target/kyc-models` for local development from `lr_engine` |
| `KYC_ENC_KEY` | Existing 32-byte key in hex for encrypted scan receipts and legacy records |
| `KYC_HASH_SECRET` | Existing secret of at least 32 bytes for duplicate checks. Changing it breaks historical matching. Migrate older indexes before changing the key. |
| `KYC_EPHILID_PUBLIC_KEY` | Optional 32-byte Ed25519 issuer public key in hex for printed ePhilID PH1 signatures. An invalid setting disables KYC. |
| `KYC_FACE_THRESHOLD` | SFace cosine threshold, at least 0.363 and below 1. There is no default. Calibrate with consented, representative positive and negative pairs before use. |

Leave `KYC_TESTNET_ENROLLMENT`, `KYC_VERIFIER_URL`, `KYC_VERIFIER_TOKEN` and `KYC_ATTESTATION_PUBLIC_KEY` unset for local tests. The first command below checks the schema, settings and model loader without starting the server or background jobs. The second starts the application.

```sh
SQLX_OFFLINE=true cargo run --locked --bin lr_engine -- kyc-check
SQLX_OFFLINE=true cargo run --locked --bin lr_engine
```

`GET /kyc/status` returns the chosen `verification_mode`. Restart the backend after changing settings. Invalid or conflicting settings disable verification. A failed evidence check never retries under a weaker policy.

| Mode | Checks and result |
| --- | --- |
| `local` | The Rust server checks the ID layout, dates, face match, head motion, two anti-spoofing models per frame and a one-time test wallet signature. It sends no evidence to another verifier. The account stays pending. No wallet link or approval is stored. |
| `testnet` | [Isolated Sprint 2 demo](../scripts/CREDIT_IDENTITY.md#self-hosted-testnet-demo). Requires explicit opt-in and a dedicated database and registry. Server checks and wallet proof can queue registration. Confirmation activates only the Testnet account. Renewals require the same document. No external verifier is contacted. |
| `signed` | The server additionally verifies signed evidence from a trusted capture and identity system locally. A separate wallet signature can then queue registration. Activation waits for Testnet confirmation. |
| `service` | The server sends evidence to the explicitly configured HTTPS verifier after local checks pass. A successful decision allows the enrollment signature. |

## Automatic face capture

Run `bash scripts/kyc_models.sh` before building the full frontend. In a combined checkout it copies the checksum-verified YuNet detector into `lr_frontend/public/models/primelendrow/`. For separate frontend builds, put the same `face_detection_yunet_2023mar.onnx` file in that directory. The browser loads it and the ONNX Runtime worker from the app origin. Update both the frontend and API together.

The browser samples the unmirrored camera while each prompt is active. It sends short sequences of JPEG frames to the Rust backend. The camera stops automatically. No video file or face template is stored.

1. `POST /kyc/scan` returns a one-time encrypted receipt and the initial `front` prompt. Each scan expires after five minutes. This reply and the one from `/kyc/verify` give the deadline as `expires_at` and the seconds left as `expires_in`. Count down from the seconds, because a phone clock can be minutes off.
2. `POST /kyc/capture` takes `attempt`, `receipt` and exactly five 640 × 480 JPEG frames. Send five centered samples for alignment. Each movement then includes the previous accepted frame, one intermediate sample and three fresh samples holding the requested pose. The head must be steady across those three.
3. The server checks one face, both presentation models, face continuity, pose progression and repeated frames. It consumes each receipt atomically and returns a fresh receipt and the next prompt. After alignment the server requests both turns in random order, optionally asks for an extra center view, and finishes facing forward. Each movement has a 20-second deadline. A null prompt ends capture.
4. `POST /kyc/verify` requires the final receipt, attempt, original ID and three accepted endpoints in turn order followed by the final front view. The server checks their digests, matches all three against the ID portrait and each other, and applies the configured evidence policy. Client scores or decisions cannot advance the flow. A failed check requires a fresh scan.
5. For authenticated evidence the server checks the document and trusted subject against existing enrollments before requesting a wallet signature. Database uniqueness checks still apply at submission. Cross-document matching depends on the same trusted subject across documents.
6. `POST /kyc/submit` takes the attempt, wallet address and signature. HTTP 202 means registration is pending. Poll `GET /kyc/status` for the confirmed revision and refresh the session. Local wallet tests return HTTP 200 with no registration.

Deploy both applications together. Local capture uses migration 057. Automated issuance and renewal also need migration 058. During capture, the attempt’s session hash commits to the session and the current receipt. A successful claim restores the original binding before issuing another prompt or wallet challenge. Old receipts cannot continue across the upgrade.

Receipt replay protection is shared across workers through PostgreSQL. The extra 15-minute check for identical decoded images is an in-memory cache per engine. It expires entries on subsequent use and resets on restart. It does not identify people across accounts. Neither sampled motion nor a face match establishes that the browser is using a genuine camera. See [NIST guidance on injected media](https://pages.nist.gov/800-63-4/sp800-63a/ial-general/). Passport chip authentication and driver’s license issuer checks require independent evidence. Default local mode keeps the account pending. The isolated demo accepts the residual risk of injected media for Testnet only.

## Signed evidence

Leave both HTTPS verifier settings unset and set `KYC_ATTESTATION_PUBLIC_KEY` using a trusted signer’s 32-byte Ed25519 public key encoded as hex. The private key belongs exclusively to the independent evidence source. The app does not issue credentials. Enrollment requires a trusted source that verifies document issuance, capture provenance, liveness and the stable subject identifier. An ordinary browser camera cannot provide these assurances by itself.

The trusted app uses the same ID file, the attempt UUID and the server's turn direction. Its output for step 3 is a JSON file with these fields.

```json
{
  "attempt": "<UUID from scan>",
  "captures": ["<front base64>", "<turn base64>", "<return base64>"],
  "attestation": {"payload": "<base64 decision bytes>", "signature": "<base64 signature>"}
}
```

Use padded standard base64. The signed payload is the exact UTF-8 decision JSON described below. For this mode, `request_sha256` is the lowercase hex SHA-256 of the following concatenation. Use raw 32-byte hashes, a single binary direction byte (1 for left or 0 for right) and a NUL terminator for each domain string.

```text
"PrimeLendRow/capture/v1\0" || direction || SHA256(document) ||
SHA256(front) || SHA256(turn) || SHA256(return)
```

The Ed25519 signature covers `"PrimeLendRow/kyc-evidence/v1\0" || payload` before base64 encoding. The attempt must be current, unspent and bound to the same session, document and mode. This is an application protocol for a trusted integration. A government ID image or QR code alone is insufficient.

## Optional HTTPS verifier

Set both `KYC_VERIFIER_URL` and `KYC_VERIFIER_TOKEN` only to use this mode. The endpoint must use HTTPS without user information, query parameters, fragments or redirects. The bearer secret needs at least 32 bytes. The startup check validates configuration. The first verification request contacts the service.

The engine POSTs JSON with `challenge` (UUID), `turn` (first turn), `poses` (the ordered browser challenge), `document` (base64 bytes), and `captures` (three base64 images in the same order as `poses`). Update existing service integrations to check both turns and the final front view. The verifier independently extracts the fields and must return HTTP 200 with the following JSON shape. The response must be 16 KiB or smaller. For this mode, hash the exact HTTP request body.

## Decision format

```json
{
  "challenge": "<same UUID>",
  "request_sha256": "<lowercase hex digest for the configured mode>",
  "authentic_document": true,
  "issuer_verified": true,
  "live_person": true,
  "injection_checks_passed": true,
  "subject": "<stable opaque person identifier>",
  "identity": {
    "id_type": "philsys",
    "id_number": "1234567812345678",
    "first_name": "TEST",
    "middle_name": "SAMPLE",
    "last_name": "EXAMPLE",
    "dob": "1998-08-05",
    "expiry": null
  }
}
```

Use the same 16–128 character subject across supported documents for one person. Allowed characters are ASCII letters, digits, underscores and hyphens. Use uppercase names, alphanumeric document numbers without separators and ISO dates. For `passport` and `drivers-license`, put all printed given names together in `first_name`, set `middle_name` to the empty string and include `expiry`. Passport parsing supports Philippine TD3 documents. The API compares every field exactly.

Three stills and a randomized turn cannot establish trusted camera origin. Only enable enrollment when the verifier can substantiate every check. If the verifier requires an issuer lookup, signed capture SDK, video or chip data, integrate that evidence before enabling it. Never return a positive flag for an unsupported check. Establish consent, retention and deletion terms for all images before sending real data.

## Test boundaries

The [MiniFASNet ONNX exports](https://github.com/QingHeYang/Silent-Face-Anti-Spoofing-onnx) use [Silent-Face preprocessing](https://github.com/minivision-ai/Silent-Face-Anti-Spoofing). Both models must assign more than half the probability mass to the live class on every frame. This starting rule needs calibration on representative devices, genuine presentations and attacks.

`bash scripts/check_integration.sh` uses disposable PostgreSQL. It tests that valid local signatures cannot activate an account, then uses synthetic verified rows to exercise expiry, duplicate enforcement, replay and atomic activation. The model test runs OCR on synthetic text, exercises both presentation models and rejects a missing face. These tests do not establish biometric accuracy or validate a real issuer. Run controlled end-to-end trials on each supported layout before rollout.

Successful enrollments store keyed duplicate indexes, an opaque member reference, wallet proof time, document type and audit metadata. Raw images, names, dates of birth, embeddings and plaintext ID numbers stay out of new database records. Legacy cases lack a stable person identifier, so cross-document deduplication with these cases is limited to existing indexes.
