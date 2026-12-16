# Automated KYC

Run these commands from `lr_engine`. The model tests use fictional text and blank images. They need no applicant data or database connection.

```sh
bash scripts/kyc_models.sh
export KYC_MODEL_DIR="$PWD/target/kyc-models"
cargo test --locked -p lr_kyc_engine -- --include-ignored
```

## Checking photos offline

With the model directory exported, run the following from `lr_engine`. The inspector calls exactly the same Rust scan as the API. It runs without the database, a wallet, or a network verifier. It prints input position, document type and outcome, with field labels on rejection. Use paths outside the working tree for private photos.

```sh
cargo run --locked -p lr_kyc_engine --example inspect -- /path/to/images/*
cargo run --locked -p lr_kyc_engine --example inspect -- --same-holder /path/to/related/*
cargo run --locked -p lr_kyc_engine --example inspect -- --expect-rejection /path/to/negative/*
```

The first command reports outcomes. The second requires extraction for all images and compares given names, surname and birth date against the first document. For matching document types it also compares the document number, middle name and expiry. Put the printed ePhilID first when comparing it with a digital copy. The third command fails if any image advances past the document scan.

### Supported layouts and limits

- Philippine National ID and digital National ID use the printed PCN, labeled names and date of birth. The short digital ID code does not replace the PCN.
- Printed ePhilID uses the observed `PH1:` QR format. The server reads the birth date from the QR and checks the printed names and PCN. Missing or unreadable codes, conflicting fields and unsupported encodings stop the scan. Keep the QR fully visible. No QR link is opened.
- The QR reader parses the COSE envelope. **It does not verify the PSA signature.** The QR data and photograph remain untrusted. Require the independent signed or service verifier to authenticate the original document, including issuer evidence, before activation. Never sign an OCR result just because the printed and encoded fields agree.
- Passport scans support the `P<PHL` and `PPPHL` prefixes. Both complete TD3 rows must be read with valid checks. A cover or a reduced image of the whole booklet often lacks enough detail. Use the photo page.
- Driver’s licenses use the name, license number, birth and expiry labels. A placeholder date is a rejection.
- Use a single upright ID in JPEG, PNG or WebP, at least 600 pixels wide and 300 high after orientation, up to 8 MiB and 16 megapixels. A smaller image can yield diagnostic labels without being eligible to advance.

`POST /kyc/scan` returns HTTP 422 for an unsuccessful document check. The structured response contains `code`, `id_type`, `message` and `fields_read`. Field labels indicate what was read, without returning partial identity values. Failed attempts count against the rate limit. A successful scan includes `paper_ephilid` for display, and a server receipt bound to the original image.

## Running local checks

The backend reads `.env` at startup. It needs `DATABASE_URL` and the private migrations through `057_automated_kyc.sql`. Use the full frontend for `/verification`. A deployment needs all seven checksum-verified files mounted read-only at `KYC_MODEL_DIR`. The container excludes `target`.

| Server setting | Purpose |
| --- | --- |
| `KYC_MODEL_DIR` | Set to `./target/kyc-models` for local development from `lr_engine` |
| `KYC_ENC_KEY` | Existing 32-byte key in hex for encrypted scan receipts and legacy records |
| `KYC_HASH_SECRET` | Existing secret of at least 32 bytes for duplicate checks. Changing it breaks historical matching. Migrate older indexes before changing the key. |
| `KYC_FACE_THRESHOLD` | SFace cosine threshold, at least 0.363 and below 1. There is no default. Calibrate with consented, representative positive and negative pairs before use. |

Leave `KYC_VERIFIER_URL`, `KYC_VERIFIER_TOKEN` and `KYC_ATTESTATION_PUBLIC_KEY` unset for local tests. The first command below checks the schema, settings and model loader without starting the server or background jobs. The second starts the application.

```sh
SQLX_OFFLINE=true cargo run --locked --bin lr_engine -- kyc-check
SQLX_OFFLINE=true cargo run --locked --bin lr_engine
```

`GET /kyc/status` returns the chosen `verification_mode`. Restart the backend after changing settings. Invalid or conflicting settings disable verification. A failed evidence check never retries under a weaker policy.

| Mode | Checks and result |
| --- | --- |
| `local` | The Rust server checks the ID layout, dates, face match, head motion, two anti-spoofing models per frame and a one-time test wallet signature. It sends no evidence to another verifier. The account stays pending. No wallet link or approval is stored. |
| `signed` | The server additionally verifies signed evidence from a trusted capture and identity system locally. A separate enrollment signature can then link the wallet and activate the account. |
| `service` | The server sends evidence to the explicitly configured HTTPS verifier after local checks pass. A successful decision allows the enrollment signature. |

## Automatic face capture

Run `bash scripts/kyc_models.sh` before building the full frontend. In a combined checkout it copies the checksum-verified YuNet detector into `lr_frontend/public/models/primelendrow/`. For separate frontend builds, put the same `face_detection_yunet_2023mar.onnx` file in that directory. The browser loads it and the ONNX Runtime worker from the app origin. Update both the frontend and API together.

In browser mode the user starts the face check once. The server chooses the first turn randomly at scan time. The `poses` response is either `["left","right","front"]` or `["right","left","front"]`. Directions are from the applicant’s perspective. Only the preview is mirrored. After each stable pose, the browser encodes the frame it just measured. When the third frame is ready the camera stops and verification starts automatically. Cancellation, tab hiding and timeout discard the unfinished sequence.

The server reconstructs the expected order from the stored attempt, checks each pose and compares all three faces with the ID portrait and each other. Both presentation checks must pass on every frame. Client decisions and scores are never accepted. A camera permission failure or missing detector cannot enable manual selfie upload. The signed capture app retains its separate v1 sequence below.

## Signed evidence

Set only `KYC_ATTESTATION_PUBLIC_KEY` among the optional settings, using a trusted signer’s 32-byte Ed25519 public key encoded as hex. The private key belongs exclusively to the independent evidence source. The app does not issue credentials. Enrollment requires a trusted source that verifies document issuance, capture provenance, liveness and the stable subject identifier. An ordinary browser camera cannot provide these assurances by itself.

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
