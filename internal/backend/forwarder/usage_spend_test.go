package forwarder

import (
	"os"
	"path/filepath"
	"testing"
	"time"

	"cursor/internal/historymetrics"
)

func TestClearProviderSpendIncludesPendingAndPreservesSessions(t *testing.T) {
	store := newUsageMergeTestStore(t)
	at := time.Now().UTC().Truncate(time.Millisecond).Add(-time.Hour)
	upsert := func(e usageFileEvent) {
		t.Helper()
		if err := store.UpsertEvent(e); err != nil {
			t.Fatal(err)
		}
	}
	check := func(want map[string]int64, total int64) {
		t.Helper()
		events, err := historymetrics.LoadRecentRequestMetrics(store.path, 0, 0, false, nil)
		if err != nil {
			t.Fatal(err)
		}
		rows := historymetrics.SummarizeProviderSpend(events)
		if len(rows) != len(want) {
			t.Fatalf("站点汇总不符 %+v，应为 %v", rows, want)
		}
		for _, r := range rows {
			if n, ok := want[r.Station]; !ok || n != r.TotalTokens {
				t.Fatalf("站点 %s 用量 %d，应为 %d", r.Station, r.TotalTokens, n)
			}
		}
		doc, err := readUsageFileDocument(store.path)
		if err != nil {
			t.Fatal(err)
		}
		if doc.Totals.TotalTokens != total || doc.Totals.TurnsTotal != 1 || doc.Totals.ValidTurnsTotal != 1 ||
			historymetrics.SummarizeEvents(events, false).TotalTokens != total || int(doc.Totals.ProviderCalls) != len(events) || len(doc.RecentEvents) != len(events)+1 {
			t.Fatalf("会话和明细未保留，汇总为 %+v，明细条数 %d", doc.Totals, len(events))
		}
	}
	old := usageFileEvent{EventID: "old", GroupName: " 甲 ", Provider: "a", At: at, InputTokens: 3}
	upsert(old)
	upsert(usageFileEvent{EventID: "turn", Kind: usageEventKindTurn, Status: usageTurnStatusDone, GroupName: "甲", At: at})
	upsert(usageFileEvent{EventID: "prior", GroupName: "甲", Provider: "a", At: at.Add(-time.Nanosecond), InputTokens: 7})
	if err := store.Flush(); err != nil {
		t.Fatal(err)
	}
	upsert(usageFileEvent{EventID: "pending", GroupName: "甲", Provider: "b", At: at, InputTokens: 11})
	upsert(usageFileEvent{EventID: "later", GroupName: "甲", Provider: "a", At: at.Add(time.Millisecond), InputTokens: 17})
	upsert(usageFileEvent{EventID: "beta", BaseURL: "https://relay.example.invalid:123/v1", At: at, InputTokens: 5})
	scope := historymetrics.ProviderSpendScope{Station: "甲", StartUnixMs: at.UnixMilli(), EndUnixMs: at.UnixMilli() + 1}
	clear := func(s historymetrics.ProviderSpendScope) {
		t.Helper()
		if err := store.ClearProviderSpend(s); err != nil {
			t.Fatal(err)
		}
	}
	clear(scope)
	check(map[string]int64{"甲": 24, "relay.example.invalid:123": 5}, 43)
	doc, err := readUsageFileDocument(store.path)
	if err != nil {
		t.Fatal(err)
	}
	if doc.EventIndex["turn"].SpendCleared || !doc.EventIndex["pending"].SpendCleared {
		t.Fatal("不应清除回合或遗漏待写入的调用")
	}
	clear(scope)
	if err := store.Flush(); err != nil {
		t.Fatal(err)
	}
	check(map[string]int64{"甲": 24, "relay.example.invalid:123": 5}, 43)
	clear(historymetrics.ProviderSpendScope{Station: "relay.example.invalid:123"})
	check(map[string]int64{"甲": 24}, 43)
	clear(historymetrics.ProviderSpendScope{AllStations: true})
	check(nil, 43)
	// 重启后同一调用补写用量，不能让已清除的旧调用再次计入站点。
	store = NewUsageFileStore(filepath.Dir(store.path))
	old.InputTokens = 4
	old.At = time.Now().UTC()
	upsert(old)
	upsert(usageFileEvent{EventID: "new", GroupName: "甲", Provider: "a", At: at, InputTokens: 13})
	if err := store.Flush(); err != nil {
		t.Fatal(err)
	}
	check(map[string]int64{"甲": 13}, 57)
	if err := store.Reset(); err != nil {
		t.Fatal(err)
	}
	remaining, err := historymetrics.LoadRecentRequestCount(store.path)
	if err != nil || remaining != 0 {
		t.Fatalf("原有的完整重置异常，剩余 %d，错误 %v", remaining, err)
	}
}

func TestClearProviderSpendRejectsInvalidScopeAndKeepsPendingOnFailure(t *testing.T) {
	store := newUsageMergeTestStore(t)
	if err := store.UpsertEvent(usageFileEvent{EventID: "item", Provider: "站点", InputTokens: 11}); err != nil {
		t.Fatal(err)
	}
	for _, scope := range []historymetrics.ProviderSpendScope{{}, {Station: " "}, {Station: "甲", AllStations: true}, {AllStations: true, StartUnixMs: -1}, {Station: "甲", EndUnixMs: -1}, {Station: "乙", StartUnixMs: 15, EndUnixMs: 15}} {
		if err := store.ClearProviderSpend(scope); err == nil {
			t.Fatalf("不应清除无效范围 %+v", scope)
		}
	}
	if err := os.WriteFile(store.path, []byte("{"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := store.ClearProviderSpend(historymetrics.ProviderSpendScope{AllStations: true}); err == nil {
		t.Fatal("损坏文件未报告失败")
	}
	body, err := os.ReadFile(store.path)
	if err != nil || string(body) != "{" {
		t.Fatal("清除失败不应覆盖原文件")
	}
	if err := os.WriteFile(store.path, []byte("{}"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := store.Flush(); err != nil {
		t.Fatal(err)
	}
	if e := assertUsageMergeLookup(t, store, "item", 11); e.SpendCleared {
		t.Fatal("清除失败不得重试用户的清除操作")
	}
}

func TestClearProviderSpendConcurrentWriters(t *testing.T) {
	store := newUsageMergeTestStore(t)
	service := &Service{usageStore: store}
	other := NewUsageFileStore(filepath.Dir(store.path))
	t.Cleanup(func() {
		if err := other.Flush(); err != nil {
			t.Error(err)
		}
	})
	if err := store.UpsertEvent(usageFileEvent{EventID: "old", GroupName: "甲", InputTokens: 1}); err != nil {
		t.Fatal(err)
	}
	if err := store.Flush(); err != nil {
		t.Fatal(err)
	}
	if err := store.UpsertEvent(usageFileEvent{EventID: "pending", GroupName: "甲", InputTokens: 5}); err != nil {
		t.Fatal(err)
	}

	// 活动服务合并排队的请求，另一个写入者同时补写旧调用并追加其他站点。
	start := make(chan struct{})
	results := make(chan error, 2)
	go func() {
		<-start
		results <- service.ClearProviderSpend(historymetrics.ProviderSpendScope{Station: "甲"})
	}()
	go func() {
		<-start
		for _, event := range []usageFileEvent{
			{EventID: "old", GroupName: "甲", InputTokens: 7},
			{EventID: "other", GroupName: "乙", InputTokens: 11},
		} {
			if err := other.UpsertEvent(event); err != nil {
				results <- err
				return
			}
		}
		results <- other.Flush()
	}()
	close(start)
	for range 2 {
		if err := <-results; err != nil {
			t.Error(err)
		}
	}
	doc, err := readUsageFileDocument(store.path)
	if err != nil {
		t.Fatal(err)
	}
	if doc.Totals.TotalTokens != 23 || doc.Totals.ProviderCalls != 3 ||
		!doc.EventIndex["old"].SpendCleared || !doc.EventIndex["pending"].SpendCleared || doc.EventIndex["other"].SpendCleared {
		t.Fatalf("并发清除遗漏调用或影响其他站点，汇总为 %+v，事件为 %+v", doc.Totals, doc.EventIndex)
	}
}
