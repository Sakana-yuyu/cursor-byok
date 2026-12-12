package forwarder

import (
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"cursor/gen/agentv1"
)

func TestGrokBuildCheckpointKeepsProjectedUsageOnAppend(t *testing.T) {
	root := t.TempDir()
	store := NewConversationFileStore(root)
	service := newServiceWithDependencies(store, NewHistoryProjector(), nil, nil, NewStreamBroker())
	t.Cleanup(service.CloseDebugRecorder)
	const id = "grok-projection-usage"
	initial := &ConversationFile{ConversationID: id, RootConversationID: id, Mode: "agent", NextTurnSeq: 1, NextEntrySeq: 1, TokenDetailsMaxTokens: 32000}
	previous, err := store.SaveConversationWithEntries(id, initial, []HistoryEntry{testUserMessageEntry(t, 1, "r", "长对话")})
	if err != nil {
		t.Fatal(err)
	}
	stream, err := service.broker.OpenStream("r", id, 1, "model-a", "model-a", agentv1.AgentMode_AGENT_MODE_AGENT, "长对话")
	if err != nil {
		t.Fatal(err)
	}
	if err := service.replaceCheckpointConversation(stream, previous); err != nil {
		t.Fatal(err)
	}
	projection := &contextProjectionState{ModelKey: "model-a", ContextWindowTokens: 32000, Mode: contextProjectionModeSummary, Summary: "短摘要"}
	if err := service.persistPreparedContextUsage(stream, 4322, projection); err != nil {
		t.Fatal(err)
	}
	if _, err := service.appendConversationEntries(stream, id, []HistoryEntry{newMetadataEntry(1, "r", "note", map[string]any{"done": true})}); err != nil {
		t.Fatal(err)
	}
	if err := service.updateConversationTokenState(stream, id, turnUsageSnapshot{InputTokens: 8293}, "provider-a", false); err != nil {
		t.Fatal(err)
	}
	if err := service.flushCheckpointPersistSync(stream, id); err != nil {
		t.Fatal(err)
	}
	current, _, _, err := service.snapshotCheckpointConversation(stream)
	if err != nil {
		t.Fatal(err)
	}
	saved, err := NewConversationFileStore(root).LoadConversation(id)
	if err != nil {
		t.Fatal(err)
	}
	for place, item := range map[string]*ConversationFile{"内存": current, "重载": saved} {
		if item == nil || item.TokenDetailsUsedTokens != 8293 || item.TokenDetailsUsageView != contextProjectionUsageView(projection) || len(item.Entries) != 2 {
			t.Errorf("%s中的用量、压缩视图或历史在追加时丢失", place)
		}
	}
}

func TestGrokBuildCheckpointDuringBackgroundAppend(t *testing.T) {
	root := t.TempDir()
	store := NewConversationFileStore(root)
	service := newServiceWithDependencies(store, NewHistoryProjector(), nil, nil, NewStreamBroker())
	t.Cleanup(service.CloseDebugRecorder)
	const id = "grok-background"
	initial := &ConversationFile{ConversationID: id, RootConversationID: id, Mode: "agent", NextTurnSeq: 1, NextEntrySeq: 1}
	current, err := store.SaveConversationWithEntries(id, initial, []HistoryEntry{testUserMessageEntry(t, 1, "r", "开始")})
	if err != nil {
		t.Fatal(err)
	}
	stream := &ActiveStream{ConversationID: id}
	if err := service.replaceCheckpointConversation(stream, current); err != nil {
		t.Fatal(err)
	}
	note := func(name string) []HistoryEntry {
		return []HistoryEntry{newMetadataEntry(1, "r", name, map[string]any{"step": name})}
	}
	if _, _, err := store.AppendEntries(id, note("background")); err != nil {
		t.Fatal(err)
	}
	if err := service.appendCheckpointEntries(stream, note("snapshot")); err != nil {
		t.Fatal(err)
	}

	// 阻塞磁盘写入，确保下一条消息发生在快照之后，避免依靠调度速度碰运气。
	key := filepath.Clean(store.lockPath(id))
	unlock := sync.OnceFunc(acquireConversationProcessLock(key))
	defer unlock()
	done := make(chan error, 1)
	go func() { done <- service.flushCheckpointPersistSync(stream, id) }()
	deadline := time.Now().Add(5 * time.Second)
	for {
		conversationProcessLocksMu.Lock()
		waiting := conversationProcessLocks[key].refs >= 2
		conversationProcessLocksMu.Unlock()
		if waiting {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("写入没有进入等待状态")
		}
		time.Sleep(time.Millisecond)
	}
	if _, err := service.appendConversationEntries(stream, id, note("late")); err != nil {
		t.Fatal(err)
	}
	unlock()
	if err := <-done; err != nil {
		t.Fatal(err)
	}
	if err := service.flushCheckpointPersistSync(stream, id); err != nil {
		t.Fatal(err)
	}
	saved, err := NewConversationFileStore(root).LoadConversation(id)
	if err != nil {
		t.Fatal(err)
	}
	memory, _, _, err := service.snapshotCheckpointConversation(stream)
	if err != nil {
		t.Fatal(err)
	}
	for _, c := range []*ConversationFile{saved, memory} {
		if len(c.Entries) != 4 || c.NextEntrySeq != 5 {
			t.Fatalf("写入过程中丢失或重复消息，数量 %d，下条编号 %d", len(c.Entries), c.NextEntrySeq)
		}
		for i, name := range []string{"background", "snapshot", "late"} {
			if c.Entries[i+1].Seq != int64(i+2) || !strings.Contains(string(c.Entries[i+1].Payload), name) {
				t.Fatalf("第 %d 条追加历史的顺序或内容错误", i+1)
			}
		}
	}
}

func TestCheckpointPersistDebouncesDiskWrites(t *testing.T) {
	historyRoot := t.TempDir()
	store := NewConversationFileStore(historyRoot)
	service := newServiceWithDependencies(store, NewHistoryProjector(), nil, nil, NewStreamBroker())
	conversationID := "aaaaaaaa-0000-0000-0000-000000000001"
	conversation := &ConversationFile{
		ConversationID:     conversationID,
		RootConversationID: conversationID,
		Mode:               "agent",
		NextTurnSeq:        1,
		NextEntrySeq:       1,
	}
	persisted, err := store.SaveConversationWithEntries(conversationID, conversation, []HistoryEntry{
		testUserMessageEntry(t, 1, "request-1", "hello"),
	})
	if err != nil {
		t.Fatalf("SaveConversationWithEntries() error = %v", err)
	}

	stream, err := service.broker.OpenStream("request-1", conversationID, 1, "model-a", "model-a", agentv1.AgentMode_AGENT_MODE_AGENT, "hello")
	if err != nil {
		t.Fatalf("OpenStream() error = %v", err)
	}
	if err := service.replaceCheckpointConversation(stream, persisted); err != nil {
		t.Fatalf("replaceCheckpointConversation() error = %v", err)
	}

	before := snapshotConversationFiles(t, historyRoot, conversationID)
	for index := 0; index < 4; index++ {
		if _, err := service.appendConversationEntries(stream, conversationID, []HistoryEntry{
			newMetadataEntry(1, "request-1", "note", map[string]any{"index": index}),
		}); err != nil {
			t.Fatalf("appendConversationEntries(%d) error = %v", index, err)
		}
	}

	time.Sleep(50 * time.Millisecond)
	assertConversationFilesUnchanged(t, historyRoot, conversationID, before)

	if err := service.flushCheckpointPersistSync(stream, conversationID); err != nil {
		t.Fatalf("flushCheckpointPersistSync() error = %v", err)
	}

	loaded, err := store.LoadConversation(conversationID)
	if err != nil {
		t.Fatalf("LoadConversation() error = %v", err)
	}
	if len(loaded.Entries) != 5 {
		t.Fatalf("entry count = %d, want 5 after flush", len(loaded.Entries))
	}
}

func TestCheckpointPersistFlushOnTerminalPhase(t *testing.T) {
	historyRoot := t.TempDir()
	store := NewConversationFileStore(historyRoot)
	service := newServiceWithDependencies(store, NewHistoryProjector(), nil, nil, NewStreamBroker())
	conversationID := "aaaaaaaa-0000-0000-0000-000000000002"
	conversation := &ConversationFile{
		ConversationID:     conversationID,
		RootConversationID: conversationID,
		Mode:               "agent",
		NextTurnSeq:        1,
		NextEntrySeq:       1,
	}
	persisted, err := store.SaveConversationWithEntries(conversationID, conversation, []HistoryEntry{
		testUserMessageEntry(t, 1, "request-2", "hello"),
	})
	if err != nil {
		t.Fatalf("SaveConversationWithEntries() error = %v", err)
	}

	stream, err := service.broker.OpenStream("request-2", conversationID, 1, "model-a", "model-a", agentv1.AgentMode_AGENT_MODE_AGENT, "hello")
	if err != nil {
		t.Fatalf("OpenStream() error = %v", err)
	}
	if err := service.replaceCheckpointConversation(stream, persisted); err != nil {
		t.Fatalf("replaceCheckpointConversation() error = %v", err)
	}
	if _, err := service.appendConversationEntries(stream, conversationID, []HistoryEntry{
		newMetadataEntry(1, "request-2", "note", map[string]any{"done": true}),
	}); err != nil {
		t.Fatalf("appendConversationEntries() error = %v", err)
	}

	service.setTurnPhase(stream, TurnPhaseCompleted)

	loaded, err := store.LoadConversation(conversationID)
	if err != nil {
		t.Fatalf("LoadConversation() error = %v", err)
	}
	if len(loaded.Entries) != 2 {
		t.Fatalf("entry count = %d, want 2 after terminal flush", len(loaded.Entries))
	}
	contextPath := filepath.Join(historyRoot, conversationID, conversationContextFileName)
	if _, err := store.LoadConversation(conversationID); err != nil {
		t.Fatalf("context still readable at %s: %v", contextPath, err)
	}
}

// 回归：防抖定时器回调与同步 flush 并发进入 persistCheckpointDelta 时，
// 旧实现会各自快照同一批 pending、重复落盘，甚至把含重复条目的文件写回内存
// checkpoint。persistMu 串行化后，并发调用不得产生磁盘重复条目。
func TestCheckpointPersistConcurrentCallsDoNotDuplicateEntries(t *testing.T) {
	historyRoot := t.TempDir()
	store := NewConversationFileStore(historyRoot)
	service := newServiceWithDependencies(store, NewHistoryProjector(), nil, nil, NewStreamBroker())
	conversationID := "aaaaaaaa-0000-0000-0000-000000000003"
	conversation := &ConversationFile{
		ConversationID:     conversationID,
		RootConversationID: conversationID,
		Mode:               "agent",
		NextTurnSeq:        1,
		NextEntrySeq:       1,
	}
	persisted, err := store.SaveConversationWithEntries(conversationID, conversation, []HistoryEntry{
		testUserMessageEntry(t, 1, "request-3", "hello"),
	})
	if err != nil {
		t.Fatalf("SaveConversationWithEntries() error = %v", err)
	}

	stream, err := service.broker.OpenStream("request-3", conversationID, 1, "model-a", "model-a", agentv1.AgentMode_AGENT_MODE_AGENT, "hello")
	if err != nil {
		t.Fatalf("OpenStream() error = %v", err)
	}
	if err := service.replaceCheckpointConversation(stream, persisted); err != nil {
		t.Fatalf("replaceCheckpointConversation() error = %v", err)
	}
	if _, err := service.appendConversationEntries(stream, conversationID, []HistoryEntry{
		newMetadataEntry(1, "request-3", "note", map[string]any{"kind": "concurrent-flush"}),
	}); err != nil {
		t.Fatalf("appendConversationEntries() error = %v", err)
	}

	const concurrency = 8
	var wg sync.WaitGroup
	for index := 0; index < concurrency; index++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			_ = service.persistCheckpointDelta(stream, conversationID)
		}()
	}
	wg.Wait()

	loaded, err := store.LoadConversation(conversationID)
	if err != nil {
		t.Fatalf("LoadConversation() error = %v", err)
	}
	if len(loaded.Entries) != 2 {
		t.Fatalf("entry count = %d, want 2 (user message + single metadata entry, no duplicates)", len(loaded.Entries))
	}

	stream.mu.Lock()
	checkpointCount := len(stream.CheckpointConversation.Entries)
	stream.mu.Unlock()
	if checkpointCount != 2 {
		t.Fatalf("memory checkpoint entry count = %d, want 2", checkpointCount)
	}
}
