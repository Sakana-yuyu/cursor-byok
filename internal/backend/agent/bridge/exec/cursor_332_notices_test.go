package execbridge

import (
	"strings"
	"testing"

	"cursor/gen/agentv1"
)

func ptrPolicyReason(v agentv1.McpPolicyBlockedReason) *agentv1.McpPolicyBlockedReason { return &v }

// Cursor 3.32 新增的 MCP 策略拦截原因必须转成模型可见文本。
func TestConvertMcpErrorIncludesPolicyBlockedReason(t *testing.T) {
	result := convertMcpResult(&agentv1.McpResult{Result: &agentv1.McpResult_Error{Error: &agentv1.McpError{
		Error:               "blocked by admin policy",
		PolicyBlockedReason: ptrPolicyReason(agentv1.McpPolicyBlockedReason_MCP_POLICY_BLOCKED_REASON_DENYLIST),
	}}})
	text := result.GetError().GetError()
	for _, want := range []string{"blocked by admin policy", "Policy blocked reason: MCP server is on the denylist."} {
		if !strings.Contains(text, want) {
			t.Fatalf("mcp error text missing %q:\n%s", want, text)
		}
	}

	plain := convertMcpResult(&agentv1.McpResult{Result: &agentv1.McpResult_Error{Error: &agentv1.McpError{
		Error: "plain failure",
	}}})
	if strings.Contains(plain.GetError().GetError(), "Policy blocked reason:") {
		t.Fatalf("unspecified policy reason should not emit notice: %q", plain.GetError().GetError())
	}
}

// Cursor 3.32 新增的 McpAppDocument 在重放前必须受到文本与元数据大小截断保护。
func TestTruncateMcpToolResultTruncatesAppDocument(t *testing.T) {
	bigText := strings.Repeat("a", mcpReplayTextItemLimit+256)
	bigMeta := strings.Repeat("b", mcpReplayStructuredLimit+256)
	in := &agentv1.McpToolResult{
		Result: &agentv1.McpToolResult_Success{
			Success: &agentv1.McpSuccess{
				McpAppDocument: &agentv1.McpAppDocument{
					Uri:      "ui://demo/app",
					MimeType: "text/html",
					Text:     bigText,
					MetaJson: &bigMeta,
				},
			},
		},
	}

	out := truncateMcpToolResultForReplay(in)
	appDoc := out.GetSuccess().GetMcpAppDocument()
	if appDoc == nil {
		t.Fatal("mcp_app_document unexpectedly nil")
	}
	if len(appDoc.GetText()) >= len(bigText) {
		t.Fatalf("mcp_app_document.text was not truncated: len=%d", len(appDoc.GetText()))
	}
	if len(appDoc.GetMetaJson()) >= len(bigMeta) {
		t.Fatalf("mcp_app_document.meta_json was not truncated: len=%d", len(appDoc.GetMetaJson()))
	}
	// 原对象不能被原地修改。
	if len(in.GetSuccess().GetMcpAppDocument().GetText()) != len(bigText) {
		t.Fatal("input mcp_app_document mutated in place")
	}
}
