#!/usr/bin/env bash
# Prepare the checksum-pinned files the Rust loader accepts. Never fetch models on a request.
set -euo pipefail
cd "$(dirname "$0")/.."
directory=${KYC_MODEL_DIR:-"$PWD/target/kyc-models"}
mkdir -p "$directory"
rapid=https://huggingface.co/SWHL/RapidOCR/resolve/main
opencv=https://media.githubusercontent.com/media/opencv/opencv_zoo/main/models
minifas=https://raw.githubusercontent.com/QingHeYang/Silent-Face-Anti-Spoofing-onnx/main/onnx

model_sha256() {
    if command -v sha256sum >/dev/null; then
        sha256sum "$1" | cut -d ' ' -f1
    else
        shasum -a 256 "$1" | cut -d ' ' -f1
    fi
}

install_kyc_model() {
    local name=$1 digest=$2 url=$3
    local target="$directory/$name" local_copy="../lr_frontend/public/models/primelendrow/$name"
    if [[ -f "$target" ]]; then
        [[ $(model_sha256 "$target") == "$digest" ]] || { echo "Unexpected checksum for $name" >&2; exit 1; }
    else
        local tmp
        tmp=$(mktemp "$directory/kyc.XXXXXXXX")
        if [[ -f "$local_copy" && $(model_sha256 "$local_copy") == "$digest" ]]; then
            cp "$local_copy" "$tmp"
        else
            curl --fail --location --silent --show-error --proto '=https' --proto-redir '=https' --max-time 180 "$url" -o "$tmp"
        fi
        [[ $(model_sha256 "$tmp") == "$digest" ]] || { echo "Unexpected checksum for $name" >&2; exit 1; }
        chmod 644 "$tmp"
        mv "$tmp" "$target"
    fi
    echo "Verified $name"
}

install_kyc_model det.onnx d2a7720d45a54257208b1e13e36a8479894cb74155a5efe29462512d42f49da9 "$rapid/PP-OCRv4/ch_PP-OCRv4_det_infer.onnx"
install_kyc_model rec.onnx ef7abd8bd3629ae57ea2c28b425c1bd258a871b93fd2fe7c433946ade9b5d9ea "$rapid/PP-OCRv3/en_PP-OCRv3_rec_infer.onnx"
install_kyc_model en_dict.txt 5662df9d2d03f0e8ca0d3b0649d6acbab904b6a14b3d3521463c71c37c668ce3 https://raw.githubusercontent.com/PaddlePaddle/PaddleOCR/main/ppocr/utils/en_dict.txt
install_kyc_model face_detection_yunet_2023mar.onnx 8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4 "$opencv/face_detection_yunet/face_detection_yunet_2023mar.onnx"
install_kyc_model face_recognition_sface_2021dec.onnx 0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79 "$opencv/face_recognition_sface/face_recognition_sface_2021dec.onnx"
install_kyc_model 2.7_80x80_MiniFASNetV2.onnx 0cbe5caec95c31de9d2ef845cb85407d76aecd1b6a2c0e343f7d35306bfbccb8 "$minifas/2.7_80x80_MiniFASNetV2.onnx"
install_kyc_model 4_0_0_80x80_MiniFASNetV1SE.onnx a25886a85cdcfa2c4ea23edb71de35f250c17827b4cadd253a972b28c80fdf1e "$minifas/4_0_0_80x80_MiniFASNetV1SE.onnx"
# Share only YuNet for browser pose guidance. The backend rechecks every image.
if [[ -d ../lr_frontend/public ]]; then
    detector=face_detection_yunet_2023mar.onnx
    web=../lr_frontend/public/models/primelendrow
    mkdir -p "$web"
    if ! cmp -s "$directory/$detector" "$web/$detector"; then
        cp "$directory/$detector" "$web/$detector"
    fi
fi
echo "KYC_MODEL_DIR=$directory"
