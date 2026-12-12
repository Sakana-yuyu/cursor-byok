package forwarder

import (
	"strings"
	"time"
)

const checkpointPersistDebounce = 250 * time.Millisecond

func maxEntrySeq(entries []HistoryEntry) int64 {
	var maxSeq int64
	for _, entry := range entries {
		if entry.Seq > maxSeq {
			maxSeq = entry.Seq
		}
	}
	return maxSeq
}

func syncCheckpointPersistBaseline(stream *ActiveStream, conversation *ConversationFile) {
	if stream == nil {
		return
	}
	stream.CheckpointLastPersistedEntrySeq = maxEntrySeq(conversationEntries(conversation))
}

func conversationEntries(conversation *ConversationFile) []HistoryEntry {
	if conversation == nil {
		return nil
	}
	return conversation.Entries
}

func (service *Service) scheduleCheckpointPersist(stream *ActiveStream, conversationID string) {
	if service == nil || service.store == nil || stream == nil {
		return
	}
	conversationID = strings.TrimSpace(conversationID)
	if conversationID == "" {
		return
	}
	stream.mu.Lock()
	if stream.CheckpointPersistTimer != nil {
		stream.CheckpointPersistTimer.Stop()
	}
	conversationIDCopy := conversationID
	stream.CheckpointPersistTimer = time.AfterFunc(checkpointPersistDebounce, func() {
		_ = service.persistCheckpointDelta(stream, conversationIDCopy)
	})
	stream.mu.Unlock()
}

func (service *Service) flushCheckpointPersistSync(stream *ActiveStream, conversationID string) error {
	if service == nil || service.store == nil || stream == nil {
		return nil
	}
	stream.mu.Lock()
	if stream.CheckpointPersistTimer != nil {
		stream.CheckpointPersistTimer.Stop()
		stream.CheckpointPersistTimer = nil
	}
	stream.mu.Unlock()
	return service.persistCheckpointDelta(stream, conversationID)
}

func (service *Service) persistCheckpointDelta(stream *ActiveStream, conversationID string) error {
	if service == nil || service.store == nil || stream == nil {
		return nil
	}
	conversationID = strings.TrimSpace(conversationID)
	if conversationID == "" {
		return nil
	}

	// 与手动压缩、终态写入串行，始终先获取持久化锁再读取流快照。
	stream.CheckpointPersistMu.Lock()
	defer stream.CheckpointPersistMu.Unlock()

	stream.mu.Lock()
	if stream.CheckpointConversation == nil {
		stream.mu.Unlock()
		return nil
	}
	// 只取消当前快照的计时器。磁盘写入期间新增的消息有自己的计时器。
	if stream.CheckpointPersistTimer != nil {
		stream.CheckpointPersistTimer.Stop()
		stream.CheckpointPersistTimer = nil
	}
	conversation := cloneConversationFile(stream.CheckpointConversation)
	lastPersisted := stream.CheckpointLastPersistedEntrySeq
	stream.mu.Unlock()

	var pending []HistoryEntry
	for _, entry := range conversation.Entries {
		if entry.Seq > lastPersisted {
			pending = append(pending, entry)
		}
	}
	if len(pending) == 0 {
		return service.syncConversationRecord(conversationID, conversation)
	}

	// 在同一把文件锁下提交本轮用量和新增消息。存储层会重新分配新增序号。
	conversation.NextEntrySeq = pending[0].Seq
	persisted, err := service.store.SaveConversationWithEntries(conversationID, conversation, pending)
	if err != nil {
		return err
	}
	stream.mu.Lock()
	defer stream.mu.Unlock()
	stream.CheckpointLastPersistedEntrySeq = maxEntrySeq(persisted.Entries)
	// 后台工具也能直接追加历史。保留磁盘上的结果，并给快照之后的消息重新编号。
	current := stream.CheckpointConversation
	if current != nil && len(persisted.Entries) > len(conversation.Entries) && len(current.Entries) >= len(conversation.Entries) {
		late := current.Entries[len(conversation.Entries):]
		current.Entries = persisted.Entries
		current.ContextVersion = persisted.ContextVersion
		current.NextEntrySeq = persisted.NextEntrySeq
		current.NextTurnSeq = max(current.NextTurnSeq, persisted.NextTurnSeq)
		if len(late) > 0 {
			appendEntriesInPlace(current, resetEntrySequences(late))
		}
	}
	return nil
}
