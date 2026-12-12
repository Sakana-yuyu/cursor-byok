package bridge

import (
	"os"
	"path/filepath"
	"testing"
	"time"

	"cursor/internal/appdata"
)

func TestGrokMetricsRangeIncludesLegacyAndRetainedTotals(t *testing.T) {
	t.Setenv(appdata.RootDirEnvVar, t.TempDir())
	p := appdata.UsageFilePath()
	if err := os.MkdirAll(filepath.Dir(p), 0700); err != nil {
		t.Fatal(err)
	}
	const data = `{
		"totals":{"turns_total":20,"valid_turns_total":18,"invalid_turns_total":2},
		"recent_events":[
			{"event_id":"turn::00000000-1111-4111-8111-000000000001","kind":"turn_finalized","status":"canceled","at":"2026-12-12T00:01:00Z"},
			{"event_id":"00000000-1111-4111-8111-000000000001::11111111-2222-4333-8444-555555555555-0-aAbB","kind":"provider_call","status":"completed","role":"parent","at":"2026-12-12T00:01:00Z","output_tokens":1},
			{"event_id":"00000000-1111-4111-8111-000000000002::11111111-2222-4333-8444-555555555555-1-1AbB","kind":"provider_call","status":"completed","role":"parent","at":"2026-12-12T00:02:00Z","output_tokens":1},
			{"event_id":"00000000-1111-4111-8111-000000000002::11111111-2222-4333-8444-555555555555-0-aAbB","kind":"provider_call","status":"completed","role":"parent","at":"2026-12-11T23:59:00Z","output_tokens":1},
			{"event_id":"00000000-1111-4111-8111-000000000003::11111111-2222-4333-8444-555555555555-0-aAbB","kind":"provider_call","status":"completed","role":"subagent","at":"2026-12-12T00:02:00Z","output_tokens":1},
			{"event_id":"00000000-1111-4111-8111-000000000004::11111111-2222-4333-8444-555555555555-0-aAbB","kind":"provider_call","status":"completed","role":"parent","execution_mode":"parent","at":"2026-12-12T00:02:00Z","output_tokens":1},
			{"event_id":"00000000-1111-4111-8111-000000000005::11111111-2222-4333-8444-555555555555-1-aAbB","kind":"provider_call","status":"completed","role":"parent","at":"2026-12-12T00:02:00Z","output_tokens":1}
		]
	}`
	if err := os.WriteFile(p, []byte(data), 0600); err != nil {
		t.Fatal(err)
	}
	s := NewMetricsService(nil, nil, nil)
	start := time.Date(2026, 12, 12, 0, 0, 0, 0, time.UTC)
	for _, tc := range []struct {
		from, to              int64
		total, valid, invalid int
	}{
		{0, 0, 21, 19, 2},
		{start.UnixMilli(), start.Add(time.Hour).UnixMilli(), 2, 1, 1},
		{start.UnixMilli(), start.Add(2 * time.Minute).UnixMilli(), 1, 0, 1},
	} {
		got, err := s.GetMetricsRangeSummary(tc.from, tc.to, "")
		if err != nil {
			t.Fatal(err)
		}
		if got.TurnsTotal != tc.total || got.ValidTurnsTotal != tc.valid || got.InvalidTurnsTotal != tc.invalid {
			t.Errorf("轮次/有效/异常 = %d/%d/%d，期望 %d/%d/%d", got.TurnsTotal, got.ValidTurnsTotal, got.InvalidTurnsTotal, tc.total, tc.valid, tc.invalid)
		}
	}
	if after, err := os.ReadFile(p); err != nil || string(after) != data {
		t.Fatal("统计查询改写了历史文件")
	}
}
