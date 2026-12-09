//! 内置脚本片段：Rhai 脚本的「基础库」，seed 进 `rule_fragments`（`kind='script'`）。
//!
//! 定位：只放**平台无关、无业务语义**的工具函数，用来补标准库不趁手的地方
//! （安全取值、路径下钻、文本切分、网格几何、`mem_*` 包装）。玩法规则、平台细节
//! 一律留在各游戏 / 各业务的脚本里，不要往这里加。
//!
//! 为什么不接 Rhai 官方 package：
//! - `rhai-fs` / `rhai-rand` / `rhai-chrono` 这类要么需要 IO / 随机 / 时间，
//!   与沙箱约束冲突；要么引入新的 crate 依赖与构建期拉取，收益抵不上成本；
//! - 官方内置 StandardPackage（数组 `map/filter/reduce/sort`、字符串 `split/trim/
//!   contains/to_upper`、数学 `abs/min/max/sign`、`parse_int`、Map `keys/values`）
//!   在 `Engine::new()` 里已经全量启用，本模块只包装它缺的、或每次都要写三行的部分。
//!
//! 命名：片段名即 rhai 命名空间，**不能带点**（`ns::fn` 里的点会被解析成属性访问），
//! 所以统一 `builtin_<domain>`；工具侧禁止写这个前缀（见
//! [`common::api::policy::POLICY_BUILTIN_FRAGMENT_PREFIX`]）。
//!
//! 演进：只加函数、不改已有签名（rhai 编译期不校验命名空间，改签名只会在运行期炸）。

/// 一条内置片段：名字（=命名空间）、说明（检索面）、源码。
pub struct BuiltinFragment {
    /// 命名空间（`builtin_*`）
    pub name: &'static str,
    /// 人类可读说明：用途 + 导出签名 + 检索关键词（`list_policy_fragments` 的 keyword 匹配它）
    pub description: &'static str,
    /// rhai 纯函数库源码
    pub body: &'static str,
}

/// 全部内置片段（seed 的初始版本，DB 是运行期权威）。
pub const BUILTIN_FRAGMENTS: &[BuiltinFragment] = &[VALUE, TEXT, GRID, CACHE];

pub const VALUE: BuiltinFragment = BuiltinFragment {
    name: "builtin_value",
    description: "值访问与类型兜底：get_or(map,key,fallback) 取键缺省；dig(root,\"a.b.0\",fallback) 按点路径安全下钻 Map/Array（缺键、越界、类型不符都回 fallback）；pick(map,keys) 投影子集；num_or(v,fallback) 容错转整数；list_or(v,fallback) 保证是数组。关键词：value, map, get, dig, path, pick, num, list, fallback, 取值, 下钻, 路径, 兜底, 类型转换",
    body: r#"
// 取 Map 的键，不存在就返回兜底值（不必先写 `if key in map`）。
fn get_or(map, key, fallback) {
    if type_of(map) == "map" && key in map { map[key] } else { fallback }
}

// 按 "a.b.0.c" 这样的点路径下钻；Map 用键、Array 用下标，任一步失败就回兜底。
fn dig(root, path, fallback) {
    let cur = root;
    for seg in path.to_string().split(".") {
        if seg == "" { continue; }
        let kind = type_of(cur);
        if kind == "map" {
            if !(seg in cur) { return fallback; }
            cur = cur[seg];
        } else if kind == "array" {
            try {
                let idx = seg.parse_int();
                if idx < 0 || idx >= cur.len { return fallback; }
                cur = cur[idx];
            } catch (err) {
                return fallback;
            }
        } else {
            return fallback;
        }
    }
    cur
}

// 只保留存在的键，用来把大 payload 缩成 hint 需要的子集。
fn pick(map, keys) {
    let out = #{};
    if type_of(map) != "map" { return out; }
    for key in keys {
        if key in map { out[key] = map[key]; }
    }
    out
}

// 转整数：整数原样，浮点截断，数字字符串按 trim + parse_int 解析，其余回兜底。
fn num_or(value, fallback) {
    let kind = type_of(value);
    if kind == "i64" { return value; }
    if kind == "f64" { return value.to_int(); }
    if kind == "string" {
        // ⚠️ rhai 的 `trim()` 是**原地**修改（返回 unit），不能写成 `value.trim().parse_int()`。
        let text = value;
        text.trim();
        try { return text.parse_int(); } catch (err) { return fallback; }
    }
    fallback
}

// 保证拿到数组（缺失 / 类型不符时用兜底）。
fn list_or(value, fallback) {
    if type_of(value) == "array" { value } else { fallback }
}
"#,
};

pub const TEXT: BuiltinFragment = BuiltinFragment {
    name: "builtin_text",
    description: "文本处理：tokens(s,sep) 切分并去掉空白与空项；contains_any(s,needles) 命中任一子串；int_or(s,fallback) 容错解析整数。关键词：text, string, split, tokens, contains, parse_int, trim, 文本, 字符串, 切分, 分词, 解析, 整数",
    body: r#"
// 切分并清洗：与 `split` 不同，会 trim 每个片段并丢掉空项（"a, ,b," -> ["a","b"]）。
fn tokens(text, separator) {
    let out = [];
    for part in text.to_string().split(separator.to_string()) {
        // ⚠️ `trim()` 原地改字符串并返回 unit：必须先把片段绑到变量再 trim。
        let item = part;
        item.trim();
        if item != "" { out.push(item); }
    }
    out
}

// 子串命中任一即 true（用于关键词 / 标记匹配）。
fn contains_any(text, needles) {
    let haystack = text.to_string();
    for needle in needles {
        if haystack.contains(needle.to_string()) { return true; }
    }
    false
}

// 容错取整：解析失败回兜底，不抛错（脚本主路径不该因脏数据整帧降级）。
fn int_or(text, fallback) {
    let value = text.to_string();
    value.trim();
    // ⚠️ `try/catch` 的 catch 分支不把值透传成表达式结果，两侧都要显式 return。
    try {
        return value.parse_int();
    } catch (err) {
        return fallback;
    }
}
"#,
};

pub const GRID: BuiltinFragment = BuiltinFragment {
    name: "builtin_grid",
    description: "网格几何（与平台无关）：dirs4()/dirs8() 方向表（#{dx,dy}）；step(x,y,dir) 走一步；neighbors4(x,y) 四邻；manhattan/chebyshev(x1,y1,x2,y2) 距离；in_bounds(x,y,w,h) 越界判定；clamp(v,lo,hi) 夹取。关键词：grid, cell, tile, neighbor, direction, distance, bounds, clamp, 网格, 坐标, 邻接, 方向, 距离, 越界, 夹取",
    body: r#"
// 四方向：上、右、下、左（dy 向下为正的屏幕坐标系）。
fn dirs4() {
    [#{ dx: 0, dy: -1 }, #{ dx: 1, dy: 0 }, #{ dx: 0, dy: 1 }, #{ dx: -1, dy: 0 }]
}

// 八方向：先四正后四斜。
fn dirs8() {
    [
        #{ dx: 0, dy: -1 }, #{ dx: 1, dy: -1 }, #{ dx: 1, dy: 0 }, #{ dx: 1, dy: 1 },
        #{ dx: 0, dy: 1 }, #{ dx: -1, dy: 1 }, #{ dx: -1, dy: 0 }, #{ dx: -1, dy: -1 }
    ]
}

// 按方向走一步，返回新坐标（不修改入参）。
fn step(x, y, dir) {
    #{ x: x + dir.dx, y: y + dir.dy }
}

// 四邻坐标（含越界项，需要时再用 in_bounds 过滤）。
fn neighbors4(x, y) {
    let out = [];
    for dir in dirs4() { out.push(step(x, y, dir)); }
    out
}

fn manhattan(x1, y1, x2, y2) {
    abs(x1 - x2) + abs(y1 - y2)
}

fn chebyshev(x1, y1, x2, y2) {
    max(abs(x1 - x2), abs(y1 - y2))
}

fn in_bounds(x, y, width, height) {
    x >= 0 && y >= 0 && x < width && y < height
}

// 标准库里没有 clamp（min/max 只能两两套）。
fn clamp(value, low, high) {
    if value < low { low } else if value > high { high } else { value }
}
"#,
};

pub const CACHE: BuiltinFragment = BuiltinFragment {
    name: "builtin_cache",
    description: "会话级缓存（mem_* 包装，按 build 重置）：first_time(key) 首次为 true；bump(key) 自增并返回计数；load(key,fallback)/store(key,value) 读写；log(key,item,max) 有界日志；clear(key) 清除。关键词：cache, memory, mem, counter, dedupe, once, log, 缓存, 记忆, 计数, 去重, 首次, 日志, 有界",
    body: r#"
// 首次调用返回 true，之后 false（去重 / 只做一次）。
fn first_time(key) {
    if mem_exists(key) { false } else { mem_set(key, 1); true }
}

// 计数自增，返回新值（振荡 / 连续重复判定）。
fn bump(key) {
    mem_incr(key, 1)
}

// 读缓存，缺失时返回兜底值。
fn load(key, fallback) {
    if mem_exists(key) { mem_get(key) } else { fallback }
}

fn store(key, value) {
    mem_set(key, value);
}

// 有界日志：只留最近 max 条，避免把会话记忆撑爆。
fn log(key, item, max) {
    mem_push_bounded(key, item, max);
}

fn clear(key) {
    mem_clear(key);
}
"#,
};

#[cfg(test)]
#[path = "builtin_fragments_tests.rs"]
mod tests;
