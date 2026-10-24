//! `baiji serve`：常驻进程模式，通过标准输入输出与桌宠交换按行分隔的 JSON 消息。

pub mod approver;
pub mod events;
pub mod status;
pub mod wire;
