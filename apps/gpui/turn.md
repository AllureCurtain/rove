请检查第 {{run}} 组分页结果，列出边界情况，给出修复代码和补丁。

### 分页检查 · {{id}}

文件 `src/page.rs` 里最后一页的结束位置可能超出数组。先把起点限制在记录总数内，再用 **饱和加法** 计算终点。附件 `pages.csv` 中的空集、整页和末尾不足一页的样本都能复用这组规则。对应记录 {{id}}

```rust
use std::ops::Range;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Page {
    start: usize,
    size: usize,
}
impl Page {
    fn range(self, total: usize) -> Range<usize> {
        let start = self.start.min(total);
        let end = start.saturating_add(self.size).min(total);
        start..end
    }
    fn rows<T>(self, rows: &[T]) -> &[T] {
        &rows[self.range(rows.len())]
    }
    fn next(self, total: usize) -> Option<Self> {
        let end = self.range(total).end;
        if self.size == 0 || end >= total {
            return None;
        }
        Some(Self { start: end, size: self.size })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn final_page() {
        let rows = [1, 2, 3];
        let page = Page { start: 2, size: 2 };
        assert_eq!(page.rows(&rows), &[3]);
        assert_eq!(page.next(rows.len()), None);
    }
    #[test]
    fn large_page() {
        let page = Page { start: 2, size: usize::MAX };
        assert_eq!(page.range(5), 2..5);
        assert_eq!(page.range(0), 0..0);
    }
}
// {{id}}
```

| 样本 | 记录数 | 请求范围 | 返回范围 |
| --- | ---: | --- | --- |
| 空集 | 0 | 0..20 | 0..0 |
| 整页 | 40 | 20..40 | 20..40 |
| 末页 | 43 | 40..60 | 40..43 |
| {{id}} | 43 | 60..80 | 43..43 |

```diff
--- a/src/page.rs
+++ b/src/page.rs
@@ -1,4 +1,6 @@
 fn range(self, total: usize) -> Range<usize> {
-    let end = self.start + self.size;
-    self.start..end
+    let start = self.start.min(total);
+    let end = start.saturating_add(self.size).min(total);
+    // {{id}}
+    start..end
 }
```

**复核结果**　越界请求返回空页。工具 `cargo test` 的模拟记录包含两项通过。写入 `src/page.rs` 仍需审批，待确认的问题是每页默认显示多少条记录。检查编号 {{id}}
