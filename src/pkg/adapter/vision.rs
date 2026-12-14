//! 视觉降级的占位文案（**唯一格式点**）
//!
//! 两条无视觉降级路径共用这里的措辞：
//! - Agent：`dao/cortex/native` 把 `ChatMessage::UserMultimodal` 降成纯文本；
//! - Decision：`dao/cerebellum` 把 state content parts 里的 `image_url` 剥掉。
//!
//! 为什么抽出来：文案手写两遍时，改一处漏一处既不会编译报错、也不会测试变红，
//! 最后同一个产品里出现两种「图片没展示」的说法。格式（包裹符号、句读）只在这里定，
//! 各层只决定**主体**是谁（「当前模型」/「当前决策模型」）。

/// 生成「图片未展示」占位说明（前缀两个换行，接在正文尾部）
///
/// `subject` 说明是谁不吃图：让读者一眼看出是**这条 provider 的能力位**决定的，
/// 而不是系统把附件丢了。
pub fn omitted_images_note(count: usize, subject: &str) -> String {
    format!("\n\n[图片附件：共 {count} 张未展示：{subject}不支持视觉输入]")
}
