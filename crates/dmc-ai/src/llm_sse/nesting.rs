//! 只扫描新到达的 SSE 数据，判断多行 JSON 容器是否可能闭合。

/// 容器闭合时仍由 serde 完整校验字段、括号类型与 JSON 语法。
#[derive(Default)]
pub(super) struct JsonNesting {
    depth: usize,
    in_string: bool,
    escaped: bool,
    started: bool,
    finished: bool,
}

impl JsonNesting {
    /// 已收到非空白的根值，用于区别前导空白和帧中的结束标记。
    pub(super) fn started(&self) -> bool {
        self.started
    }

    /// 返回本段是否首次闭合根容器。畸形或不完整的帧在边界处报错。
    pub(super) fn scan(&mut self, bytes: &[u8]) -> bool {
        if self.finished {
            return false;
        }
        for &byte in bytes {
            if !self.started {
                if byte.is_ascii_whitespace() {
                    continue;
                }
                self.started = true;
            }
            if self.in_string {
                if self.escaped {
                    self.escaped = false;
                } else if byte == b'\\' {
                    self.escaped = true;
                } else if byte == b'"' {
                    self.in_string = false;
                }
                continue;
            }
            match byte {
                b'"' => self.in_string = true,
                b'{' | b'[' => self.depth += 1,
                b'}' | b']' => {
                    self.depth = self.depth.saturating_sub(1);
                    if self.depth == 0 {
                        self.finished = true;
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }
}
