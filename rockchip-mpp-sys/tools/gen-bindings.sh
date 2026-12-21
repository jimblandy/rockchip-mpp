#!/bin/sh
# Regenerate src/bindings.rs from a checkout of the mpp sources.
# Usage: tools/gen-bindings.sh /path/to/mpp
set -eu
MPP="${1:?usage: $0 /path/to/mpp}"
HERE="$(cd "$(dirname "$0")" && pwd)"
bindgen "$HERE/wrapper.h" \
    --output "$HERE/../src/bindings.rs" \
    --allowlist-function 'mpp_(create|init|destroy|check_support_format|show_support_format|show_color_format)' \
    --allowlist-function 'mpp_(frame|packet|buffer|meta|task_meta|enc_cfg|dec_cfg|enc_ref_cfg)_.*' \
    --blocklist-function '.*_k$' \
    --allowlist-type 'MppApi|MppApi_t|MPP_RET|MpiCmd|MppCtxType|MppCodingType|MppFrame.*|MppPacket|MppPktSeg.*|MppBuffer.*|MppMeta.*|MppPortType|MppPollType|MppTask.*|MppEnc(HeaderMode|SeiMode|RcMode|SplitMode|SplitOutMode)|MppEncRcMode_e|MppFmtLayout|MppCfgStrFmt' \
    --allowlist-var 'MPP_FRAME_.*|MPP_BUFFER_FLAGS_.*|MPP_BUFFER_TYPE_MASK|MPP_PACKET_FLAG_.*' \
    --rustified-enum 'NEVER' \
    --no-layout-tests \
    --no-doc-comments \
    --use-core \
    --no-prepend-enum-name \
    --default-enum-style consts \
    -- -I"$MPP/inc" -ffreestanding --target=aarch64-unknown-linux-gnu
