package bridge

import (
	"os"
	"testing"

	"cursor/internal/appdata"
	"cursor/internal/client"
	"cursor/internal/historymetrics"
)

func TestClearProviderSpendWithoutRunningProxy(t *testing.T) {
	t.Setenv(appdata.RootDirEnvVar, t.TempDir())
	if err := os.MkdirAll(appdata.HistoryRootPath(), 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(appdata.UsageFilePath(), []byte(`{
 "schema_version":2,
 "totals":{"provider_calls":2,"total_tokens":56,"turns_total":1},
 "recent_events":[
 {"event_id":"1","at":"2026-01-01T00:00:00Z","provider":"a","total_tokens":25},
 {"event_id":"2","at":"2026-01-02T00:00:00Z","provider":"b","total_tokens":31}
 ]}`), 0600); err != nil {
		t.Fatal(err)
	}
	proxy := &ProxyService{core: &client.ProxyService{}}
	metrics := NewMetricsService(nil, nil, nil)
	if err := proxy.ClearProviderSpend(historymetrics.ProviderSpendScope{Station: "a"}); err != nil {
		t.Fatal(err)
	}
	list, err := metrics.GetProviderSpendSummary(0, 0)
	if err != nil || len(list) != 1 || list[0].Station != "b" {
		t.Fatalf("清除一个站点失败 %+v %v", list, err)
	}
	if err := proxy.ClearProviderSpend(historymetrics.ProviderSpendScope{AllStations: true}); err != nil {
		t.Fatal(err)
	}
	list, err = metrics.GetProviderSpendSummary(0, 0)
	if err != nil || len(list) != 0 {
		t.Fatalf("清空站点后还有 %d 条记录，错误 %v", len(list), err)
	}
	n, err := metrics.GetRecentRequestMetricsCount()
	if err != nil || n != 2 {
		t.Fatalf("请求明细条数 %d，错误 %v", n, err)
	}
	home, err := metrics.GetHomeMetricsSummary()
	if err != nil || home.ProviderCallsTotal != 2 || home.TurnsTotal != 1 || home.RequestTokensTotal != 56 {
		t.Fatalf("会话统计异常 %+v %v", home, err)
	}
}
