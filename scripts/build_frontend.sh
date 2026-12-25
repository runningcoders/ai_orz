#!/bin/bash
# 前端构建 + 产物复制（dx build --release → dist/）
#
# 【唯一实现】「构建产物怎么进 dist/」只在这里：
# prod.sh build（make build / make build-fe）、Dockerfile frontend-builder 阶段、
# CI release 打包链路全部复用本脚本。
# 依赖：dx（dioxus-cli）、wasm32-unknown-unknown target；
# Tailwind CSS 编译由 frontend/build.rs 在 dx build 时自动触发。

set -e

# shellcheck source=./lib/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib/common.sh"

# dx build 结束（含失败退出）后立刻清掉本次产生的 *.rcgu.o
trap clean_generated_rcgu EXIT

cd "$REPO_ROOT/frontend"
export BACKEND_API_URL=${BACKEND_API_URL:-http://localhost:3000}

# 先清理再编译：删 1 天前的旧哈希副本（前端 wasm 产物同样按指纹累积）
clean_stale_artifacts

# dx 对 public/ 是「全量覆盖 + 增量累积」：源目录里删掉的文件会留在上一次的输出目录里，
# 再被 `cp -R $DX_OUTPUT_DIR/.` 一起带进 dist（docs 目录重构后曾残留 wiki/、other/、
# CODE_WIKI.md 等旧结构，用户看到的「文档中心」因此混着过期产物）。
# 构建前清掉输出目录里的 docs 快照，让 dx 按当前 public/docs 重新生成。
for docs_out in \
    target/dx/frontend/release/web/public/docs \
    "$REPO_ROOT/target/dx/frontend/release/web/public/docs" \
    target/dx/frontend/web/public/docs \
    "$REPO_ROOT/target/dx/frontend/web/public/docs"; do
    if [ -d "$docs_out" ]; then
        rm -rf "$docs_out"
    fi
done

# dx build 的退出码不再用 `|| true` 吞掉：dx 失败（如 wasm-opt 挂）时可能没产出或产出残缺，
# 静默沿用旧 dist / 复制出缺 index.html 的垃圾都比直接失败更坏 → 失败即 exit 1，不碰 dist
DX_RC=0
dx build --release 2>&1 || DX_RC=$?
if [ "$DX_RC" -ne 0 ]; then
    echo "❌ dx build 失败（退出码 ${DX_RC}），不写 dist" >&2
    exit 1
fi

# 查找编译产物（dx 可能输出到 frontend/target 或 workspace 根 target，优先新构建产物，pkg 仅作最后回退）
DX_OUTPUT_DIR=""
if [ -d target/dx/frontend/release/web/public ]; then
    DX_OUTPUT_DIR="target/dx/frontend/release/web/public"
elif [ -d "$REPO_ROOT/target/dx/frontend/release/web/public" ]; then
    DX_OUTPUT_DIR="$REPO_ROOT/target/dx/frontend/release/web/public"
elif [ -d target/dx/frontend/web/public ]; then
    DX_OUTPUT_DIR="target/dx/frontend/web/public"
elif [ -d "$REPO_ROOT/target/dx/frontend/web/public" ]; then
    DX_OUTPUT_DIR="$REPO_ROOT/target/dx/frontend/web/public"
elif [ -d pkg ]; then
    DX_OUTPUT_DIR="pkg"
fi

if [ -n "$DX_OUTPUT_DIR" ]; then
    # dx 报成功也可能留下残缺产物（缺 index.html）→ 视为构建失败，不落 dist
    # （pkg 旧回退目录本就没有 index.html，入口是源码 index.html，豁免）
    if [ "$DX_OUTPUT_DIR" != "pkg" ] && [ ! -f "$DX_OUTPUT_DIR/index.html" ]; then
        echo "❌ dx 产物缺 index.html（${DX_OUTPUT_DIR}），不写 dist" >&2
        exit 1
    fi
    mkdir -p "$REPO_ROOT/dist"
    cp index.html "$REPO_ROOT/dist/"
    # 新版 dx 产出带 hash 的资源（assets/frontend-*.js 等）并在 index.html 中注入引用，
    # 因此除 pkg 回退路径外，直接整体复制 dx 输出目录（含注入后的 index.html 与 assets/）
    if [ "$DX_OUTPUT_DIR" != "pkg" ]; then
        rm -rf "$REPO_ROOT/dist"
        mkdir -p "$REPO_ROOT/dist"
        cp -R "$DX_OUTPUT_DIR/." "$REPO_ROOT/dist/"
    else
        # 旧版 dx / pkg 回退：固定文件名复制到 dist/pkg/
        mkdir -p "$REPO_ROOT/dist/pkg"
        if [ -f "$DX_OUTPUT_DIR/frontend_bg.wasm" ]; then
            cp "$DX_OUTPUT_DIR/frontend_bg.wasm" "$REPO_ROOT/dist/pkg/"
        fi
        if [ -f "$DX_OUTPUT_DIR/frontend.js" ]; then
            cp "$DX_OUTPUT_DIR/frontend.js" "$REPO_ROOT/dist/pkg/"
        fi
        if [ -d "$DX_OUTPUT_DIR/snippets" ]; then
            cp -r "$DX_OUTPUT_DIR/snippets" "$REPO_ROOT/dist/pkg/"
        fi
    fi
    # 复制 public/ 静态资源（output.css / vendor / docs 等，index.html 直接引用）
    # 注：新版 dx 已把 public 资产并入输出目录，此处幂等覆盖兼容两种情况
    if [ -d public ]; then
        cp -r public/. "$REPO_ROOT/dist/"
    fi
    # dx 输出目录会累积历史构建的 hash 资产，清理未被入口引用的旧文件
    # 做法：从 index.html 出发沿文本产物（js/css/html…）做引用闭包——wasm 只被 js 引用，
    # 且旧 js 也会引用旧 wasm，必须传递追溯，否则删掉旧 js 后旧 wasm 仍会被误判为「有引用」
    # 性能：按文件一次 grep，避免「每个资产都对整个 assets/ 扫一遍」的 O(n²)（后者会反复读几十 MB wasm）
    if [ -d "$REPO_ROOT/dist/assets" ]; then
        asset_names=$(mktemp)
        referenced=$(mktemp)
        scanned=$(mktemp)
        ls -1 "$REPO_ROOT/dist/assets" > "$asset_names"
        grep -hoF -f "$asset_names" "$REPO_ROOT/dist/index.html" 2>/dev/null | sort -u > "$referenced" || true
        while true; do
            pending=$(grep -vxF -f "$scanned" "$referenced" 2>/dev/null || true)
            [ -z "$pending" ] && break
            printf '%s\n' "$pending" >> "$scanned"
            while IFS= read -r name; do
                case "$name" in
                    *.js|*.mjs|*.css|*.json|*.html|*.map|*.svg|*.txt)
                        [ -f "$REPO_ROOT/dist/assets/$name" ] || continue
                        grep -hoF -f "$asset_names" "$REPO_ROOT/dist/assets/$name" 2>/dev/null \
                            | sort -u >> "$referenced" || true
                        ;;
                esac
            done <<< "$pending"
            sort -u -o "$referenced" "$referenced"
        done
        while IFS= read -r name; do
            grep -qxF "$name" "$referenced" || rm -f "$REPO_ROOT/dist/assets/$name"
        done < "$asset_names"
        rm -f "$asset_names" "$referenced" "$scanned"
    fi
    echo "✅ 前端编译产物已复制"
    echo "   来源: $DX_OUTPUT_DIR"
else
    echo "⚠️  未找到前端编译产物" >&2
    exit 1
fi
