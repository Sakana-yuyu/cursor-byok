package historymetrics

import (
	"os"
	"path/filepath"
	"testing"
)

func TestClearedSpendKeepsRequestMetrics(t *testing.T) {
	path := filepath.Join(t.TempDir(), "usage.json")
	data := `{"recent_events":[
  {"event_id":"old","group_name":"甲","total_tokens":12,"spend_cleared":true},
  {"event_id":"new","kind":"provider_call","group_name":"甲","total_tokens":4},
  {"event_id":"other","kind":"provider_call","group_name":"乙","total_tokens":7},
  {"event_id":"turn","kind":"turn_finalized","total_tokens":7}
 ]}`
	if err := os.WriteFile(path, []byte(data), 0600); err != nil {
		t.Fatal(err)
	}
	requests, err := LoadRecentRequestMetrics(path, 0, 0, false, nil)
	if err != nil {
		t.Fatal(err)
	}
	summary := SummarizeEvents(requests, false)
	if len(requests) != 3 || summary.RequestCount != 3 || summary.TotalTokens != 23 {
		t.Fatalf("会话用量或请求明细发生变化，明细 %d，总量 %d", len(requests), summary.TotalTokens)
	}
	rows := SummarizeProviderSpend(requests)
	if len(rows) != 2 || rows[0].Station != "乙" || rows[0].TotalTokens != 7 || rows[1].Station != "甲" || rows[1].TotalTokens != 4 || rows[1].ProviderCalls != 1 {
		t.Fatalf("已清除的调用仍计入站点消耗，汇总为 %+v", rows)
	}
}
