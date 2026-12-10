## 变更内容

<!-- 说明做了什么、为什么做。一个 PR 只做一件逻辑事。 -->

## 关联 issue

<!-- Closes #123 -->

## 测试

- [ ] 跑过 `make check`（本地或 CI）
- [ ] 新增/修改的测试通过
- [ ] 手动验证（写明环境、步骤、结果）

## 安全与兼容

- [ ] 不涉及 pathresolver / auth / cmdrunner / uploads / zip / federation 等敏感路径
- [ ] 涉及敏感路径时，已说明攻击面和对应测试，并请求维护者 review
- [ ] 不含真实路径、凭据、token、cookie 或用户数据
- [ ] 涉及 UI 时，已做桌面/移动、浅/深色、zh/en 视觉检查

## 提交检查

- [ ] PR 标题符合 Conventional Commits（squash 后作为 commit message）
- [ ] 每个 commit 都用 `git commit -s` 添加了 DCO `Signed-off-by`
- [ ] 没有删除或跳过现有测试，没有使用类型压制
