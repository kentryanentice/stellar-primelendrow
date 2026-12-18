# Local document scan checks

## Field extraction and camera focus, 18 December 2026

The [offline camera check](README.md#checking-photos-offline) used one
previously supplied digital National ID. Each of 15 views used a width
between 810 and 1160 pixels, varying blur, uneven light, warm tint, JPEG
encoding and sometimes an outer margin. A match requires every field
to equal the clean scan.

| Engine | Exact matches | Accepted with different fields | Rejected |
| --- | ---: | ---: | ---: |
| Before field checks | 7 | 3 | 5 |
| With field checks | 8 | 0 | 7 |

The earlier differences involved the PCN or names. The new checks requested
two more retakes overall. The original camera file from the failure screenshot
was unavailable. The model test also recreates a read with only the type and
PCN using fictional text under uneven light. It recovers the names and birth
date and still fails the portrait check.

Both paper ePhilIDs, the passport and the digital National ID still extracted.
The related three documents agreed on shared fields. The five negative photos
and 25 portrait-free sheets were rejected. This set lacks a positive,
unexpired driver's license and a positive physical PhilID.

In a separate browser preview test, ten of twelve clear renderings across
three frame sizes were ready to capture. The other two prompted for visible
corners. All four blurred views stopped automatic capture. These checks
measure repeatability on a few files. Physical phone and broader applicant
testing are still needed.

## Camera simulations, 17 December 2026

An offline Chromium canvas stream rendered four previously supplied files at
different scales. The camera code selected and encoded a frame, then the
local Rust models read the JPEG. Each successful extraction was compared
against every identity field from that file's direct scan.

| Input | Matched | Rejected |
| --- | ---: | --- |
| Newer paper ePhilID, seven straight views including portrait framing | 6 | 1 unreadable QR on a 645 × 432 card |
| Same paper ePhilID, four perspective views | 2 | 2 inconsistent reads |
| Earlier paper ePhilID, passport, digital National ID at two resolutions each | 6 | 0 |

Of these 17 views, 11 auto-captured and 6 used manual capture to test
submissions despite a framing prompt. Ten automatic and four manual
captures matched. The previous single-frame path matched four of the
seven straight views. In a separate stress test, two tilted images drawn
as individual one-pixel strips both failed, one during text detection
and one with conflicting reads.

These repeated images do not measure accuracy on physical phones or across
applicants. Test with consented camera photos across devices, backgrounds,
lighting, laminate reflections and worn documents before setting release
criteria. The simulation had no valid unexpired license for a positive test.

## Paper ePhilID follow-up, 17 December 2026

The original 960-pixel OCR passes disagreed on a newly supplied paper
ePhilID surname. Both passes at 832 pixels matched the printed names and
PCN to the decoded QR. The updated scanner extracted this document and the
earlier paper ePhilID. The earlier passport and digital National ID still
agreed with the earlier paper ID on their shared fields.

The five earlier negative inputs and 25 synthetic text sheets still failed
the document scan. These 34 checks reuse previous inputs. Only the new
paper ePhilID was added. They cover extraction and portrait detection.
Issuer authenticity, the live holder and population-wide accuracy remain
unverified by this test. No personal images or extracted values are fixtures.

## Original baseline

Run on 16 December 2026 with the Rust engine and the checksum-pinned ONNX models. The 42 inputs were used during development. These checks do not measure a production acceptance rate, fraud detection, or the issuer’s decision. Private images, extracted values and downloaded samples are excluded from the source tree.

## Eight supplied inputs

| Input | Result |
| --- | --- |
| Printed ePhilID | Read printed names and PCN. Obtained birth date from the PH1 QR. The names and PCN agreed with the QR. |
| Passport photo page | Read both 44-character rows and passed the document number, birth, expiry, optional data and composite checks. |
| Digital National ID | Extracted the printed fields. The PCN and middle name agreed with the paper version. |
| License example | Rejected placeholder dates. |
| Small passport photo page | Rejected for resolution. |
| Tilted license | Read four field groups and rejected the expired document. |
| National ID specimen | Read three field groups and rejected the portrait. |
| Small two-page passport image | Rejected for resolution. |

The given names, surname and birth date agreed across all three successful scans. No signature from PSA was verified in this local run. No liveness, face comparison, wallet signature or account activation was attempted.

## 34 additional inputs

| Test set | Expected fields matched before the portrait check | Other outcomes |
| --- | --- | --- |
| 10 fictional National ID label sheets | 9 | 1 invalid date rejected |
| 10 fictional license label sheets | 9 | 1 expired document rejected |
| 5 text sheets rendered from [UniData synthetic Philippine passport metadata](https://huggingface.co/datasets/ud-synthetic/philippine-passports/tree/main) | 3 | 2 incomplete machine-readable reads |
| 9 public example images and illustrations | No field-level reference | All 9 stopped at the document scan |

All 25 text sheets lacked a portrait. None advanced to the capture step. The field comparison used the expected name, document number, birth date and applicable expiry. The two unread passport cases remain a limitation. The text sheets isolate OCR and do not represent the mix of cameras, lighting, layouts, names or security backgrounds encountered in production.

The nine public files include alternate views of the same specimen and illustrations with little legible text. They provide rejection checks, not nine independent identities.

| Group | Public files used | Results in order |
| --- | --- | --- |
| Driver’s licenses | [Wikimedia sample](https://commons.wikimedia.org/wiki/File%3AFront_of_a_Philippine_Driver%E2%80%99s_License_%28LTO%29_sample.jpg), [digital preview](https://www.topgear.com.ph/news/motoring-news/lto-dict-digital-drivers-license-philippines-a4354-20230510), [electronic license illustration](https://www.topgear.com.ph/features/feature-articles/electronic-drivers-license-explainer-a2619-20230719) | Low resolution, specimen, unrecognized |
| National IDs | [Wikimedia sample](https://upload.wikimedia.org/wikipedia/commons/3/34/Philippine_Identification_System_%28PhilSys%29_card_sample.png), [card illustration](https://nationaliddigital.ph/national-id-sample-philippines/), [phone illustration](https://nationaliddigital.ph/how-to-get-digital-national-id/) | Low resolution, unrecognized, unrecognized |
| Passports | [Full spread](https://commons.wikimedia.org/wiki/File%3APhilippine_passport_%282016_edition%29_data_page.jpg), [cropped page](https://commons.wikimedia.org/wiki/File:Philippine_passport_(2016_edition)_data_page_(cropped).jpg), [cover](https://philippineculturaleducation.com.ph/pasaporte/) | Specimen, incomplete machine-readable lines, low resolution |

Re-run local document checks with the [offline inspector](README.md#checking-photos-offline). The model tests retain fictional text fixtures to exercise the name separator, month date and number recognition.
