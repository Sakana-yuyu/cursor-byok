package historymetrics

import "regexp"

const grokUUID = `[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}`

var legacyGrokCall = regexp.MustCompile(`^(` + grokUUID + `)::` + grokUUID + `-([0-9]+)-[A-Za-z0-9]{4}$`)

// 旧版原生通道仅记录调用。只读推算仍保留首条调用的主运行，优先使用明确的结束事件。
// 新版调用带 execution_mode，未结束时也不会提前计数。跨日按最后一次调用归属。
func legacyGrokTurns(events []usageFileEvent) []RequestMetric {
	type group struct {
		first bool
		last  usageFileEvent
	}
	groups := make(map[string]group)
	ended := make(map[string]bool)
	for _, e := range events {
		if IsTurnFinalized(e.Kind) {
			ended[e.EventID] = true
			continue
		}
		if e.Kind != KindProviderCall || e.Role != "parent" || e.ExecutionMode != "" || e.BaseURL != "" {
			continue
		}
		match := legacyGrokCall.FindStringSubmatch(e.EventID)
		if match == nil {
			continue
		}
		id := "turn::" + match[1]
		g := groups[id]
		g.first = g.first || match[2] == "0"
		if e.At.After(g.last.At) {
			g.last = e
		}
		groups[id] = g
	}
	var turns []RequestMetric
	for id, g := range groups {
		if ended[id] || !g.first || g.last.Status != "completed" || g.last.OutputTokens <= 0 {
			continue
		}
		turns = append(turns, RequestMetric{
			EventID: id, Kind: KindTurnFinalized, Status: g.last.Status, At: g.last.At,
		})
	}
	return turns
}
