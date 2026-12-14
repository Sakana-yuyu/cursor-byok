// file_store.go 负责 conversation 的两份持久化事实：state.json 与 context.json。
package forwarder

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"cursor/gen/agentv1"
	"cursor/internal/logger"
	"cursor/internal/safego"
)

const (
	conversationStateFileName          = "state.json"
	conversationContextFileName        = "context.json"
	conversationSchemaVersion          = 1
	conversationLockStaleAfter         = 30 * time.Minute
	legacyConversationLockStaleAfter   = 30 * time.Second
	conversationLockAcquireTimeout     = 30 * time.Second
	staleConversationLockRemoveTimeout = 30 * time.Second
)

var (
	conversationLockProcessStartedAt = time.Now()
	conversationProcessLocksMu       sync.Mutex
	conversationProcessLocks         = make(map[string]*conversationProcessLock)
	conversationFileLockWaitMu       sync.Mutex
	conversationFileLockWaiters      = make(map[string][]chan struct{})
)

type conversationProcessLock struct {
	mu   sync.Mutex
	refs int
}

type ConversationFileStore struct {
	root string
}

type conversationContextFile struct {
	SchemaVersion  int            `json:"schema_version"`
	ConversationID string         `json:"conversation_id"`
	Version        int64          `json:"version"`
	UpdatedAt      time.Time      `json:"updated_at"`
	Items          []HistoryEntry `json:"items"`
}

// NewConversationFileStore 创建 JSON history 文件存储。
func NewConversationFileStore(historyRoot string) *ConversationFileStore {
	return &ConversationFileStore{root: strings.TrimSpace(historyRoot)}
}

// HistoryDir 返回 history 根路径。
func (store *ConversationFileStore) HistoryDir() string {
	if store == nil {
		return ""
	}
	return store.root
}

// CreateConversation 确保指定会话对应的 state/context 文件存在并完成元数据初始化。
func (store *ConversationFileStore) CreateConversation(conversationID string, mode agentv1.AgentMode, parentConversationID string, parentToolCallID string, rootConversationID string) (*ConversationFile, error) {
	if store == nil {
		return nil, fmt.Errorf("conversation file store is nil")
	}
	return store.mutateConversation(conversationID, true, func(conversation *ConversationFile) error {
		if strings.TrimSpace(conversation.ConversationID) != "" {
			if strings.TrimSpace(conversation.Mode) == "" {
				alias, err := modeAlias(mode)
				if err != nil {
					return err
				}
				conversation.Mode = alias
			}
			return nil
		}
		now := time.Now().UTC()
		normalizedConversationID := strings.TrimSpace(conversationID)
		if normalizedConversationID == "" {
			return fmt.Errorf("conversation_id is required")
		}
		conversation.SchemaVersion = conversationSchemaVersion
		conversation.ConversationID = normalizedConversationID
		conversation.RootConversationID = strings.TrimSpace(rootConversationID)
		if conversation.RootConversationID == "" {
			conversation.RootConversationID = normalizedConversationID
		}
		conversation.ParentConversationID = strings.TrimSpace(parentConversationID)
		conversation.ParentToolCallID = strings.TrimSpace(parentToolCallID)
		alias, err := modeAlias(mode)
		if err != nil {
			return err
		}
		conversation.Mode = alias
		conversation.CreatedAt = now
		conversation.UpdatedAt = now
		conversation.NextTurnSeq = 1
		conversation.NextEntrySeq = 1
		conversation.ContextVersion = 0
		conversation.CurrentLoopStatus = "idle"
		conversation.Entries = make([]HistoryEntry, 0, 16)
		return nil
	})
}

// LoadConversation 读取 state.json + context.json。
func (store *ConversationFileStore) LoadConversation(conversationID string) (*ConversationFile, error) {
	if store == nil {
		return nil, fmt.Errorf("conversation file store is nil")
	}
	return store.mutateConversation(conversationID, false, nil)
}

// AppendEntries 把已经发生的语义事件追加到 context.json，并同步 state.json。
func (store *ConversationFileStore) AppendEntries(conversationID string, entries []HistoryEntry) (*ConversationFile, []HistoryEntry, error) {
	if store == nil {
		return nil, nil, fmt.Errorf("conversation file store is nil")
	}
	if len(entries) == 0 {
		conversation, err := store.LoadConversation(conversationID)
		return conversation, nil, err
	}
	normalizedConversationID, err := validateConversationID(conversationID)
	if err != nil {
		return nil, nil, err
	}
	if err := os.MkdirAll(store.conversationDir(normalizedConversationID), historyDirPerm); err != nil {
		return nil, nil, fmt.Errorf("create conversation directory: %w", err)
	}
	release, err := acquireConversationLock(store.lockPath(normalizedConversationID))
	if err != nil {
		return nil, nil, err
	}
	defer release()

	conversation, err := store.readConversationLocked(normalizedConversationID)
	if err != nil {
		return nil, nil, err
	}
	if conversation == nil {
		conversation = &ConversationFile{
			SchemaVersion:      conversationSchemaVersion,
			ConversationID:     normalizedConversationID,
			RootConversationID: normalizedConversationID,
			NextTurnSeq:        1,
			NextEntrySeq:       1,
			Entries:            make([]HistoryEntry, 0, 16),
			CreatedAt:          time.Now().UTC(),
		}
		alias, err := modeAlias(agentv1.AgentMode_AGENT_MODE_AGENT)
		if err != nil {
			return nil, nil, err
		}
		conversation.Mode = alias
	}
	assigned := appendEntriesInPlace(conversation, entries)
	deriveConversationLoopState(conversation)
	if err := store.writeConversationLocked(normalizedConversationID, conversation); err != nil {
		return nil, nil, err
	}
	return cloneConversationFile(conversation), assigned, nil
}

// AppendEntriesConditionally 在会话锁内「先读后决策再追加」。
//
//   - build 返回空切片表示不写盘：state.json 与 context.json 的磁盘字节完全不变。
//   - 会话不存在时直接返回 false，不会凭空创建。
//   - preserveTimestamps 为 true 时保持 created_at / updated_at 原值：appendEntriesInPlace
//     会无条件把 UpdatedAt 抬成 now，历史列表按 updated_at 做日内排序，后台对账不能
//     把成百上千条老会话的修改时间集体推到迁移时刻。新条目的 CreatedAt 会被填成会话
//     原有的 UpdatedAt，这样 normalizeLoadedConversation 的「向上抬」也不会触发。
func (store *ConversationFileStore) AppendEntriesConditionally(conversationID string, preserveTimestamps bool, build func(*ConversationFile) []HistoryEntry) (bool, error) {
	if store == nil {
		return false, fmt.Errorf("conversation file store is nil")
	}
	if build == nil {
		return false, nil
	}
	normalizedConversationID, err := validateConversationID(conversationID)
	if err != nil {
		return false, err
	}
	release, err := acquireConversationLock(store.lockPath(normalizedConversationID))
	if err != nil {
		return false, err
	}
	defer release()

	conversation, err := store.readConversationLocked(normalizedConversationID)
	if err != nil || conversation == nil {
		return false, err
	}
	entries := build(conversation)
	if len(entries) == 0 {
		return false, nil
	}
	createdAt := conversation.CreatedAt
	updatedAt := conversation.UpdatedAt
	if preserveTimestamps {
		for index := range entries {
			if entries[index].CreatedAt.IsZero() {
				entries[index].CreatedAt = updatedAt
			}
		}
	}
	appendEntriesInPlace(conversation, entries)
	if preserveTimestamps {
		conversation.CreatedAt = createdAt
		conversation.UpdatedAt = updatedAt
	}
	deriveConversationLoopState(conversation)
	if err := store.writeConversationLocked(normalizedConversationID, conversation); err != nil {
		return false, err
	}
	return true, nil
}

func (store *ConversationFileStore) SaveConversationWithEntries(conversationID string, source *ConversationFile, entries []HistoryEntry) (*ConversationFile, error) {
	if store == nil {
		return nil, fmt.Errorf("conversation file store is nil")
	}
	normalizedConversationID, err := validateConversationID(conversationID)
	if err != nil {
		return nil, err
	}
	if err := os.MkdirAll(store.conversationDir(normalizedConversationID), historyDirPerm); err != nil {
		return nil, fmt.Errorf("create conversation directory: %w", err)
	}
	release, err := acquireConversationLock(store.lockPath(normalizedConversationID))
	if err != nil {
		return nil, err
	}
	defer release()

	conversation, err := store.readConversationLocked(normalizedConversationID)
	if err != nil {
		return nil, err
	}
	if conversation == nil {
		conversation = &ConversationFile{
			SchemaVersion:      conversationSchemaVersion,
			ConversationID:     normalizedConversationID,
			RootConversationID: normalizedConversationID,
			NextTurnSeq:        1,
			NextEntrySeq:       1,
			Entries:            make([]HistoryEntry, 0, len(entries)),
			CreatedAt:          time.Now().UTC(),
		}
	}
	mergeConversationMetadata(conversation, source)
	appendEntriesInPlace(conversation, resetEntrySequences(entries))
	deriveConversationLoopState(conversation)
	if err := store.writeConversationLocked(normalizedConversationID, conversation); err != nil {
		return nil, err
	}
	return cloneConversationFile(conversation), nil
}

// UpdateConversationMeta 更新 state.json；context.json 保持不变。
func (store *ConversationFileStore) UpdateConversationMeta(conversationID string, update func(*ConversationFile) error) (*ConversationFile, error) {
	if store == nil {
		return nil, fmt.Errorf("conversation file store is nil")
	}
	normalizedConversationID, err := validateConversationID(conversationID)
	if err != nil {
		return nil, err
	}
	if err := os.MkdirAll(store.conversationDir(normalizedConversationID), historyDirPerm); err != nil {
		return nil, fmt.Errorf("create conversation directory: %w", err)
	}
	release, err := acquireConversationLock(store.lockPath(normalizedConversationID))
	if err != nil {
		return nil, err
	}
	defer release()

	conversation, err := store.readConversationLocked(normalizedConversationID)
	if err != nil {
		return nil, err
	}
	if conversation == nil {
		conversation = &ConversationFile{
			SchemaVersion:      conversationSchemaVersion,
			ConversationID:     normalizedConversationID,
			RootConversationID: normalizedConversationID,
			NextTurnSeq:        1,
			NextEntrySeq:       1,
			Entries:            make([]HistoryEntry, 0, 16),
			CreatedAt:          time.Now().UTC(),
		}
	}
	if update != nil {
		if err := update(conversation); err != nil {
			return nil, err
		}
	}
	if err := store.writeConversationMetaLocked(normalizedConversationID, conversation); err != nil {
		return nil, err
	}
	return cloneConversationFile(conversation), nil
}

// ReplaceEntries 原子替换 context.json，并同步 state.json 中的 sequence/version 状态。
func (store *ConversationFileStore) ReplaceEntries(conversationID string, entries []HistoryEntry, update func(*ConversationFile) error) (*ConversationFile, error) {
	if store == nil {
		return nil, fmt.Errorf("conversation file store is nil")
	}
	normalizedConversationID, err := validateConversationID(conversationID)
	if err != nil {
		return nil, err
	}
	if err := os.MkdirAll(store.conversationDir(normalizedConversationID), historyDirPerm); err != nil {
		return nil, fmt.Errorf("create conversation directory: %w", err)
	}
	release, err := acquireConversationLock(store.lockPath(normalizedConversationID))
	if err != nil {
		return nil, err
	}
	defer release()

	conversation, err := store.readConversationLocked(normalizedConversationID)
	if err != nil {
		return nil, err
	}
	if conversation == nil {
		conversation = &ConversationFile{
			SchemaVersion:      conversationSchemaVersion,
			ConversationID:     normalizedConversationID,
			RootConversationID: normalizedConversationID,
			NextTurnSeq:        1,
			NextEntrySeq:       1,
			Entries:            make([]HistoryEntry, 0, len(entries)),
			CreatedAt:          time.Now().UTC(),
		}
	}
	conversation.Entries = nil
	conversation.NextEntrySeq = 1
	conversation.NextTurnSeq = 1
	appendEntriesInPlace(conversation, resetEntrySequences(entries))
	if update != nil {
		if err := update(conversation); err != nil {
			return nil, err
		}
	}
	deriveConversationLoopState(conversation)
	if err := store.writeConversationLocked(normalizedConversationID, conversation); err != nil {
		return nil, err
	}
	return cloneConversationFile(conversation), nil
}

// ListConversationIDs 返回 history 根目录下包含 state/context 的 conversation id。
func (store *ConversationFileStore) ListConversationIDs() ([]string, error) {
	if store == nil {
		return nil, fmt.Errorf("conversation file store is nil")
	}
	entries, err := os.ReadDir(store.root)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return nil, nil
		}
		return nil, fmt.Errorf("scan history directory: %w", err)
	}
	ids := make([]string, 0, len(entries))
	for _, entry := range entries {
		if !entry.IsDir() {
			continue
		}
		conversationID := strings.TrimSpace(entry.Name())
		if conversationID == "" {
			continue
		}
		if ok, err := fileExists(store.statePath(conversationID)); err != nil {
			return nil, err
		} else if ok {
			ids = append(ids, conversationID)
		}
	}
	sort.Strings(ids)
	return ids, nil
}

func (store *ConversationFileStore) mutateConversation(conversationID string, createIfMissing bool, update func(*ConversationFile) error) (*ConversationFile, error) {
	normalizedConversationID, err := validateConversationID(conversationID)
	if err != nil {
		return nil, err
	}
	if err := os.MkdirAll(store.conversationDir(normalizedConversationID), historyDirPerm); err != nil {
		return nil, fmt.Errorf("create conversation directory: %w", err)
	}
	release, err := acquireConversationLock(store.lockPath(normalizedConversationID))
	if err != nil {
		return nil, err
	}
	defer release()

	conversation, err := store.readConversationLocked(normalizedConversationID)
	if err != nil {
		return nil, err
	}
	if conversation == nil {
		if !createIfMissing {
			return nil, nil
		}
		conversation = &ConversationFile{
			SchemaVersion:      conversationSchemaVersion,
			ConversationID:     normalizedConversationID,
			RootConversationID: normalizedConversationID,
			NextTurnSeq:        1,
			NextEntrySeq:       1,
			Entries:            make([]HistoryEntry, 0, 16),
			CreatedAt:          time.Now().UTC(),
		}
	}
	if update == nil {
		return cloneConversationFile(conversation), nil
	}
	if err := update(conversation); err != nil {
		return nil, err
	}
	deriveConversationLoopState(conversation)
	if err := store.writeConversationLocked(normalizedConversationID, conversation); err != nil {
		return nil, err
	}
	return cloneConversationFile(conversation), nil
}

func (store *ConversationFileStore) readConversationLocked(conversationID string) (*ConversationFile, error) {
	stateBody, err := os.ReadFile(store.statePath(conversationID))
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return nil, nil
		}
		return nil, fmt.Errorf("read conversation state: %w", err)
	}
	var conversation ConversationFile
	if err := json.Unmarshal(stateBody, &conversation); err != nil {
		// 损坏的 state 不能把会话永久卡死：隔离坏文件后按“会话不存在”处理，
		// 下一回合从 Cursor 客户端带来的 conversation_state 重建。
		quarantineCorruptHistoryFile(store.statePath(conversationID), err)
		return nil, nil
	}
	context, err := store.readContextLocked(conversationID)
	if err != nil {
		return nil, err
	}
	conversation.Entries = context
	normalizeLoadedConversation(conversationID, &conversation)
	return &conversation, nil
}

func (store *ConversationFileStore) readContextLocked(conversationID string) ([]HistoryEntry, error) {
	body, err := os.ReadFile(store.contextPath(conversationID))
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return make([]HistoryEntry, 0, 16), nil
		}
		return nil, fmt.Errorf("read conversation context: %w", err)
	}
	var context conversationContextFile
	if err := json.Unmarshal(body, &context); err != nil {
		// 同 state：隔离坏 context，按空历史继续，客户端状态会重新导入。
		quarantineCorruptHistoryFile(store.contextPath(conversationID), err)
		return make([]HistoryEntry, 0, 16), nil
	}
	return append([]HistoryEntry(nil), context.Items...), nil
}

// quarantineCorruptHistoryFile 把无法解析的历史文件改名保留为 .corrupt-<unix时间戳>。
// 隔离失败不阻塞自愈：随后的整文件原子写会直接覆盖损坏文件。
func quarantineCorruptHistoryFile(path string, decodeErr error) {
	quarantined := fmt.Sprintf("%s.corrupt-%d", path, time.Now().Unix())
	if err := os.Rename(path, quarantined); err != nil {
		logger.Warnf("forwarder quarantine corrupt history file failed path=%s err=%v", path, err)
		return
	}
	logger.Errorf("forwarder quarantined corrupt history file path=%s -> %s decode_err=%v", path, quarantined, decodeErr)
}

func (store *ConversationFileStore) writeConversationLocked(conversationID string, conversation *ConversationFile) error {
	if conversation == nil {
		return fmt.Errorf("conversation is nil")
	}
	normalizeLoadedConversation(conversationID, conversation)
	if err := store.writeContextLocked(conversationID, conversation); err != nil {
		return err
	}
	if err := store.writeConversationMetaLocked(conversationID, conversation); err != nil {
		return err
	}
	store.syncCursorTranscriptBestEffort(conversationID, conversation)
	return nil
}

func (store *ConversationFileStore) writeConversationMetaLocked(conversationID string, conversation *ConversationFile) error {
	if conversation == nil {
		return fmt.Errorf("conversation is nil")
	}
	currentLoopID := conversation.CurrentLoopID
	currentLoopStatus := conversation.CurrentLoopStatus
	currentRequestID := conversation.CurrentRequestID
	currentTurnSeq := conversation.CurrentTurnSeq
	normalizeLoadedConversation(conversationID, conversation)
	if strings.TrimSpace(currentLoopStatus) != "" && (strings.TrimSpace(currentRequestID) == "" || conversationHasRequestEntry(conversation.Entries, currentRequestID, currentTurnSeq)) {
		conversation.CurrentLoopID = currentLoopID
		conversation.CurrentLoopStatus = currentLoopStatus
		conversation.CurrentRequestID = currentRequestID
		conversation.CurrentTurnSeq = currentTurnSeq
	}
	if err := refreshConversationRuntimeState(conversation); err != nil {
		return err
	}
	metadata := cloneConversationFile(conversation)
	metadata.SchemaVersion = conversationSchemaVersion
	metadata.ContextVersion = contextVersionForEntries(conversation.Entries)
	metadata.Entries = nil
	return writeJSONFileAtomic(store.statePath(conversationID), metadata)
}

func (store *ConversationFileStore) writeContextLocked(conversationID string, conversation *ConversationFile) error {
	context := conversationContextFile{
		SchemaVersion:  conversationSchemaVersion,
		ConversationID: strings.TrimSpace(conversationID),
		Version:        contextVersionForEntries(conversation.Entries),
		UpdatedAt:      time.Now().UTC(),
		Items:          append([]HistoryEntry(nil), conversation.Entries...),
	}
	return writeJSONFileAtomic(store.contextPath(conversationID), context)
}

func (store *ConversationFileStore) syncCursorTranscriptBestEffort(conversationID string, conversation *ConversationFile) {
	if store == nil || conversation == nil {
		return
	}
	folder := normalizeAgentTranscriptsFolder(conversation.AgentTranscriptsFolder)
	if folder == "" {
		return
	}
	if err := store.syncCursorTranscript(conversationID, conversation, folder); err != nil {
		logger.Errorf("forwarder transcript sync failed conversation_id=%s err=%v", strings.TrimSpace(conversationID), err)
	}
}

func (store *ConversationFileStore) syncCursorTranscript(conversationID string, conversation *ConversationFile, transcriptsFolder string) error {
	return store.syncCursorTranscriptWithLatestStatus(conversationID, conversation, transcriptsFolder, false)
}

func (store *ConversationFileStore) syncCursorTranscriptWithLatestStatus(conversationID string, conversation *ConversationFile, transcriptsFolder string, includeLatestStatus bool) error {
	if store == nil || conversation == nil {
		return nil
	}
	path, err := cursorTranscriptPath(transcriptsFolder, conversationID)
	if err != nil {
		return err
	}
	data, err := projectCursorTranscriptJSONLWithLatestStatus(conversation, includeLatestStatus)
	if err != nil {
		return err
	}
	if len(data) == 0 {
		return nil
	}
	data = preserveCursorAppendedTurnEnded(path, data)
	return writeCursorTranscriptAtomic(path, data)
}

func (store *ConversationFileStore) SyncAllCursorTranscriptsBestEffort() {
	if store == nil {
		return
	}
	conversationIDs, err := store.ListConversationIDs()
	if err != nil {
		logger.Errorf("forwarder transcript backfill scan failed err=%v", err)
		return
	}
	for _, conversationID := range conversationIDs {
		conversation, err := store.LoadConversation(conversationID)
		if err != nil {
			logger.Errorf("forwarder transcript backfill load failed conversation_id=%s err=%v", conversationID, err)
			continue
		}
		if conversation == nil || conversation.AgentTranscriptsFolder == "" {
			continue
		}
		info, err := os.Stat(conversation.AgentTranscriptsFolder)
		if err != nil || !info.IsDir() {
			continue
		}
		if err := store.syncCursorTranscriptWithLatestStatus(conversationID, conversation, conversation.AgentTranscriptsFolder, true); err != nil {
			logger.Errorf("forwarder transcript backfill failed conversation_id=%s err=%v", conversationID, err)
		}
	}
}

func contextVersionForEntries(entries []HistoryEntry) int64 {
	var version int64
	for _, entry := range entries {
		if entry.Seq > version {
			version = entry.Seq
		}
	}
	return version
}

func deriveConversationLoopState(conversation *ConversationFile) {
	if conversation == nil {
		return
	}
	conversation.SchemaVersion = conversationSchemaVersion
	conversation.ContextVersion = contextVersionForEntries(conversation.Entries)
	fallbackStatus := firstNonEmpty(strings.TrimSpace(conversation.CurrentLoopStatus), "idle")
	requestID := strings.TrimSpace(conversation.CurrentRequestID)
	turnSeq := conversation.CurrentTurnSeq
	if requestID != "" && !conversationHasRequestEntry(conversation.Entries, requestID, turnSeq) {
		requestID = ""
		turnSeq = 0
		fallbackStatus = "idle"
	}
	for index := len(conversation.Entries) - 1; index >= 0; index-- {
		entry := conversation.Entries[index]
		if strings.TrimSpace(entry.RequestID) == "" {
			continue
		}
		if requestID == "" {
			requestID = strings.TrimSpace(entry.RequestID)
			turnSeq = entry.TurnSeq
		}
		break
	}
	status := deriveRequestLoopStatus(conversation.Entries, requestID, turnSeq, fallbackStatus)
	conversation.CurrentRequestID = requestID
	conversation.CurrentTurnSeq = turnSeq
	if requestID != "" {
		conversation.CurrentLoopID = fmt.Sprintf("%d:%s", turnSeq, requestID)
	}
	conversation.CurrentLoopStatus = status
}

func conversationHasRequestEntry(entries []HistoryEntry, requestID string, turnSeq int64) bool {
	requestID = strings.TrimSpace(requestID)
	if requestID == "" {
		return false
	}
	for _, entry := range entries {
		if strings.TrimSpace(entry.RequestID) != requestID {
			continue
		}
		if turnSeq > 0 && entry.TurnSeq > 0 && entry.TurnSeq != turnSeq {
			continue
		}
		return true
	}
	return false
}

func deriveRequestLoopStatus(entries []HistoryEntry, requestID string, turnSeq int64, fallbackStatus string) string {
	if strings.TrimSpace(requestID) == "" {
		return firstNonEmpty(strings.TrimSpace(fallbackStatus), "idle")
	}
	openToolCalls := make(map[string]struct{})
	terminalStatus := ""
	seenActivity := false
	for _, entry := range entries {
		if strings.TrimSpace(entry.RequestID) != strings.TrimSpace(requestID) {
			continue
		}
		if turnSeq > 0 && entry.TurnSeq > 0 && entry.TurnSeq != turnSeq {
			continue
		}
		switch strings.TrimSpace(entry.Kind) {
		case "tool_call":
			seenActivity = true
			toolCallID := historyEntryToolCallID(entry)
			if toolCallID == "" {
				toolCallID = fmt.Sprintf("entry:%d", entry.Seq)
			}
			openToolCalls[toolCallID] = struct{}{}
		case "tool_result", "assistant_text", "prompt_context", "request_context", "user_message":
			seenActivity = true
			if strings.TrimSpace(entry.Kind) == "tool_result" {
				if toolCallID := historyEntryToolCallID(entry); toolCallID != "" {
					delete(openToolCalls, toolCallID)
				}
			}
		case "metadata":
			var payload metadataPayload
			if err := json.Unmarshal(entry.Payload, &payload); err == nil {
				switch strings.TrimSpace(payload.Type) {
				case "turn_completed":
					terminalStatus = "completed"
				case "provider_error":
					terminalStatus = "provider_error"
				case "failed":
					terminalStatus = "failed"
				case "control":
					// interrupted 与 canceled 都是终态，但只有 canceled 会被
					// canceledReplayPolicyForEntry 识别并触发 replay 清洗；
					// interrupted 的部分输出必须原样留在模型可见历史里。
					switch strings.TrimSpace(readStringValue(payload.Value["status"])) {
					case "canceled":
						terminalStatus = "canceled"
					case conversationStatusInterrupted:
						terminalStatus = conversationStatusInterrupted
					}
				case "run_request":
					seenActivity = true
				}
			}
		}
	}
	if terminalStatus != "" {
		return terminalStatus
	}
	if len(openToolCalls) > 0 {
		return "waiting_tool"
	}
	if seenActivity {
		return "running"
	}
	return firstNonEmpty(strings.TrimSpace(fallbackStatus), "idle")
}

func (store *ConversationFileStore) conversationDir(conversationID string) string {
	return filepath.Join(store.root, conversationID)
}

func (store *ConversationFileStore) statePath(conversationID string) string {
	return filepath.Join(store.conversationDir(conversationID), conversationStateFileName)
}

func (store *ConversationFileStore) contextPath(conversationID string) string {
	return filepath.Join(store.conversationDir(conversationID), conversationContextFileName)
}

func (store *ConversationFileStore) lockPath(conversationID string) string {
	return filepath.Join(store.conversationDir(conversationID), "conversation.lock")
}

func appendEntriesInPlace(conversation *ConversationFile, entries []HistoryEntry) []HistoryEntry {
	if conversation == nil || len(entries) == 0 {
		return nil
	}
	now := time.Now().UTC()
	assigned := make([]HistoryEntry, 0, len(entries))
	maxTurnSeq := conversation.NextTurnSeq - 1
	for _, entry := range entries {
		next := entry
		if next.CreatedAt.IsZero() {
			next.CreatedAt = now
		}
		if next.Seq <= 0 {
			next.Seq = conversation.NextEntrySeq
			conversation.NextEntrySeq++
		} else if next.Seq >= conversation.NextEntrySeq {
			conversation.NextEntrySeq = next.Seq + 1
		}
		if next.TurnSeq > maxTurnSeq {
			maxTurnSeq = next.TurnSeq
		}
		conversation.Entries = append(conversation.Entries, next)
		assigned = append(assigned, next)
	}
	if maxTurnSeq+1 > conversation.NextTurnSeq {
		conversation.NextTurnSeq = maxTurnSeq + 1
	}
	if conversation.CreatedAt.IsZero() {
		conversation.CreatedAt = now
	}
	conversation.UpdatedAt = now
	conversation.ContextVersion = contextVersionForEntries(conversation.Entries)
	return assigned
}

func mergeConversationMetadata(target *ConversationFile, source *ConversationFile) {
	if target == nil || source == nil {
		return
	}
	if strings.TrimSpace(source.ConversationID) != "" {
		target.ConversationID = strings.TrimSpace(source.ConversationID)
	}
	if strings.TrimSpace(source.RootConversationID) != "" {
		target.RootConversationID = strings.TrimSpace(source.RootConversationID)
	}
	target.ParentConversationID = strings.TrimSpace(source.ParentConversationID)
	target.ParentToolCallID = strings.TrimSpace(source.ParentToolCallID)
	target.SubagentTypeName = strings.TrimSpace(source.SubagentTypeName)
	if folder := normalizeAgentTranscriptsFolder(source.AgentTranscriptsFolder); folder != "" {
		target.AgentTranscriptsFolder = folder
	}
	if strings.TrimSpace(source.Mode) != "" {
		target.Mode = strings.TrimSpace(source.Mode)
	}
	target.TokenDetailsUsedTokens = source.TokenDetailsUsedTokens
	target.TokenDetailsUsageView = source.TokenDetailsUsageView
	target.UsageAnchorTokens = source.UsageAnchorTokens
	target.UsageAnchorMessageCount = source.UsageAnchorMessageCount
	if source.TokenDetailsMaxTokens > 0 {
		target.TokenDetailsMaxTokens = source.TokenDetailsMaxTokens
	}
	target.AutoCompactionPending = source.AutoCompactionPending
	target.AutoCompactionPromptTokens = source.AutoCompactionPromptTokens
	target.AutoCompactionReserveTokens = source.AutoCompactionReserveTokens
	target.AutoCompactionTriggeredAt = source.AutoCompactionTriggeredAt
	target.AutoCompactionSourceModelCallID = source.AutoCompactionSourceModelCallID
	target.CurrentPlanText = source.CurrentPlanText
	target.CurrentPlans = clonePlanRegistryEntries(source.CurrentPlans)
	target.MCPTools = cloneMCPToolDefinitions(source.MCPTools)
	target.MCPToolsInitialized = source.MCPToolsInitialized
	target.CurrentTodos = cloneTodoItems(source.CurrentTodos)
	target.ImportedTurnIDs = cloneByteSlices(source.ImportedTurnIDs)
	target.LatestRequestPrefix = cloneConversationRequestPrefix(source.LatestRequestPrefix)
	target.LastProviderCall = cloneConversationProviderCall(source.LastProviderCall)
	if !source.CreatedAt.IsZero() && (target.CreatedAt.IsZero() || source.CreatedAt.Before(target.CreatedAt)) {
		target.CreatedAt = source.CreatedAt
	}
	if !source.UpdatedAt.IsZero() && source.UpdatedAt.After(target.UpdatedAt) {
		target.UpdatedAt = source.UpdatedAt
	}
	if source.NextTurnSeq > target.NextTurnSeq {
		target.NextTurnSeq = source.NextTurnSeq
	}
	if source.NextEntrySeq > target.NextEntrySeq {
		target.NextEntrySeq = source.NextEntrySeq
	}
	target.CurrentLoopID = strings.TrimSpace(source.CurrentLoopID)
	target.CurrentLoopStatus = strings.TrimSpace(source.CurrentLoopStatus)
	target.CurrentRequestID = strings.TrimSpace(source.CurrentRequestID)
	target.CurrentTurnSeq = source.CurrentTurnSeq
}

func normalizeLoadedConversation(conversationID string, conversation *ConversationFile) {
	if conversation == nil {
		return
	}
	conversation.SchemaVersion = conversationSchemaVersion
	if strings.TrimSpace(conversation.ConversationID) == "" {
		conversation.ConversationID = conversationID
	}
	if strings.TrimSpace(conversation.RootConversationID) == "" {
		conversation.RootConversationID = conversation.ConversationID
	}
	if conversation.NextTurnSeq <= 0 {
		conversation.NextTurnSeq = 1
	}
	if conversation.NextEntrySeq <= 0 {
		conversation.NextEntrySeq = 1
	}
	if conversation.Entries == nil {
		conversation.Entries = make([]HistoryEntry, 0, 16)
	}
	conversation.AgentTranscriptsFolder = normalizeAgentTranscriptsFolder(conversation.AgentTranscriptsFolder)
	if conversation.AgentTranscriptsFolder == "" {
		conversation.AgentTranscriptsFolder = agentTranscriptsFolderFromEntries(conversation.Entries)
	}
	for _, entry := range conversation.Entries {
		if entry.Seq >= conversation.NextEntrySeq {
			conversation.NextEntrySeq = entry.Seq + 1
		}
		if entry.TurnSeq >= conversation.NextTurnSeq {
			conversation.NextTurnSeq = entry.TurnSeq + 1
		}
		if conversation.CreatedAt.IsZero() || (!entry.CreatedAt.IsZero() && entry.CreatedAt.Before(conversation.CreatedAt)) {
			conversation.CreatedAt = entry.CreatedAt
		}
		if !entry.CreatedAt.IsZero() && entry.CreatedAt.After(conversation.UpdatedAt) {
			conversation.UpdatedAt = entry.CreatedAt
		}
	}
	if conversation.CreatedAt.IsZero() {
		conversation.CreatedAt = time.Now().UTC()
	}
	if conversation.UpdatedAt.IsZero() {
		conversation.UpdatedAt = conversation.CreatedAt
	}
	deriveConversationLoopState(conversation)
}

func validateConversationID(conversationID string) (string, error) {
	normalized := strings.TrimSpace(conversationID)
	if normalized == "" {
		return "", fmt.Errorf("conversation_id is required")
	}
	if strings.Contains(normalized, "/") || strings.Contains(normalized, string(os.PathSeparator)) {
		return "", fmt.Errorf("conversation_id must not contain path separators")
	}
	return normalized, nil
}

func writeJSONFileAtomic(path string, payload any) error {
	if err := os.MkdirAll(filepath.Dir(path), historyDirPerm); err != nil {
		return fmt.Errorf("create parent directory: %w", err)
	}
	data, err := json.Marshal(payload)
	if err != nil {
		return fmt.Errorf("marshal json: %w", err)
	}
	var pretty bytes.Buffer
	if err := json.Indent(&pretty, data, "", "  "); err == nil {
		data = pretty.Bytes()
	}
	file, tempPath, err := openUniqueArtifactTempFile(path)
	if err != nil {
		return fmt.Errorf("open temp file: %w", err)
	}
	renamed := false
	defer func() {
		if !renamed {
			_ = os.Remove(tempPath)
		}
	}()
	if _, err := file.Write(append(data, '\n')); err != nil {
		file.Close()
		return fmt.Errorf("write temp file: %w", err)
	}
	if err := file.Close(); err != nil {
		return fmt.Errorf("close temp file: %w", err)
	}
	if err := renameArtifactTempFile(tempPath, path); err != nil {
		return fmt.Errorf("rename temp file: %w", err)
	}
	renamed = true
	return syncDirectory(filepath.Dir(path))
}

func fileExists(path string) (bool, error) {
	_, err := os.Stat(path)
	if err == nil {
		return true, nil
	}
	if errors.Is(err, os.ErrNotExist) {
		return false, nil
	}
	return false, err
}

func cloneConversationFile(conversation *ConversationFile) *ConversationFile {
	if conversation == nil {
		return nil
	}
	cloned := *conversation
	cloned.CurrentPlans = clonePlanRegistryEntries(conversation.CurrentPlans)
	cloned.MCPTools = cloneMCPToolDefinitions(conversation.MCPTools)
	cloned.CurrentTodos = cloneTodoItems(conversation.CurrentTodos)
	cloned.ImportedTurnIDs = cloneByteSlices(conversation.ImportedTurnIDs)
	cloned.LatestRequestPrefix = cloneConversationRequestPrefix(conversation.LatestRequestPrefix)
	cloned.LastProviderCall = cloneConversationProviderCall(conversation.LastProviderCall)
	cloned.Entries = append([]HistoryEntry(nil), conversation.Entries...)
	return &cloned
}

func cloneConversationRequestPrefix(prefix *ConversationRequestPrefix) *ConversationRequestPrefix {
	if prefix == nil {
		return nil
	}
	cloned := *prefix
	return &cloned
}

func cloneConversationProviderCall(call *ConversationProviderCall) *ConversationProviderCall {
	if call == nil {
		return nil
	}
	cloned := *call
	return &cloned
}

func cloneByteSlices(items [][]byte) [][]byte {
	if len(items) == 0 {
		return nil
	}
	cloned := make([][]byte, 0, len(items))
	for _, item := range items {
		cloned = append(cloned, append([]byte(nil), item...))
	}
	return cloned
}

func cloneStringSlice(items []string) []string {
	if len(items) == 0 {
		return nil
	}
	return append([]string(nil), items...)
}

func acquireConversationLock(lockPath string) (func(), error) {
	releaseProcessLock := acquireConversationProcessLock(lockPath)
	releaseFileLock, err := acquireConversationFileLock(lockPath)
	if err != nil {
		releaseProcessLock()
		return nil, err
	}
	return func() {
		releaseFileLock()
		releaseProcessLock()
	}, nil
}

func acquireConversationProcessLock(lockPath string) func() {
	key := filepath.Clean(lockPath)
	conversationProcessLocksMu.Lock()
	lock := conversationProcessLocks[key]
	if lock == nil {
		lock = &conversationProcessLock{}
		conversationProcessLocks[key] = lock
	}
	lock.refs++
	conversationProcessLocksMu.Unlock()

	lock.mu.Lock()
	return func() {
		lock.mu.Unlock()
		conversationProcessLocksMu.Lock()
		lock.refs--
		if lock.refs <= 0 {
			delete(conversationProcessLocks, key)
		}
		conversationProcessLocksMu.Unlock()
	}
}

func acquireConversationFileLock(lockPath string) (func(), error) {
	deadline := time.Now().Add(conversationLockAcquireTimeout)
	var staleRemoveDeadline time.Time
	var lastStaleRemoveErr error
	for {
		waitDeadline := deadline
		if lastStaleRemoveErr != nil && staleRemoveDeadline.After(waitDeadline) {
			waitDeadline = staleRemoveDeadline
		}
		remaining := time.Until(waitDeadline)
		if remaining <= 0 {
			break
		}

		if err := os.MkdirAll(filepath.Dir(lockPath), historyDirPerm); err != nil {
			return nil, fmt.Errorf("create history lock directory: %w", err)
		}

		file, err := os.OpenFile(lockPath, os.O_CREATE|os.O_RDWR, 0o600)
		if err != nil {
			return nil, fmt.Errorf("open history lock: %w", err)
		}

		acquired, err := tryLockConversationFileExclusive(file)
		if err != nil {
			_ = file.Close()
			return nil, fmt.Errorf("lock history lock: %w", err)
		}
		if acquired {
			return finalizeConversationFileLock(file, lockPath)
		}

		if stale, staleErr := conversationLockIsStale(lockPath); staleErr != nil {
			_ = file.Close()
			return nil, staleErr
		} else if stale {
			releaseConversationFileExclusive(file)
			_ = file.Close()
			removeErr := os.Remove(lockPath)
			if removeErr == nil || errors.Is(removeErr, os.ErrNotExist) {
				lastStaleRemoveErr = nil
				staleRemoveDeadline = time.Time{}
				continue
			}
			if staleRemoveDeadline.IsZero() {
				staleRemoveDeadline = time.Now().Add(staleConversationLockRemoveTimeout)
			}
			lastStaleRemoveErr = removeErr
			continue
		}

		lastStaleRemoveErr = nil
		staleRemoveDeadline = time.Time{}

		lockResult := make(chan error, 1)
		safego.Go("forwarder:conversation-file-lock", func() {
			lockResult <- lockConversationFileExclusiveBlocking(file)
		})

		select {
		case lockErr := <-lockResult:
			if lockErr == nil {
				return finalizeConversationFileLock(file, lockPath)
			}
			_ = file.Close()
		case <-time.After(remaining):
			_ = file.Close()
			select {
			case lockErr := <-lockResult:
				if lockErr == nil {
					releaseConversationFileExclusive(file)
				}
			case <-time.After(remaining):
			}
		}

		if !waitForConversationFileLockRelease(lockPath, remaining) {
			break
		}
	}
	if lastStaleRemoveErr != nil {
		return nil, fmt.Errorf("timeout acquiring history lock %q (stale lock remove failed: %w)", lockPath, lastStaleRemoveErr)
	}
	return nil, fmt.Errorf("timeout acquiring history lock %q", lockPath)
}

func finalizeConversationFileLock(file *os.File, lockPath string) (func(), error) {
	owner := conversationLockOwnerToken()
	if err := file.Truncate(0); err != nil {
		releaseConversationFileExclusive(file)
		_ = file.Close()
		return nil, fmt.Errorf("truncate history lock: %w", err)
	}
	if _, err := file.Seek(0, 0); err != nil {
		releaseConversationFileExclusive(file)
		_ = file.Close()
		return nil, fmt.Errorf("rewind history lock: %w", err)
	}
	if _, err := file.WriteString(fmt.Sprintf("pid=%d\nowner=%s\ncreated_at=%s\n", os.Getpid(), owner, time.Now().UTC().Format(time.RFC3339Nano))); err != nil {
		releaseConversationFileExclusive(file)
		_ = file.Close()
		return nil, fmt.Errorf("write history lock metadata: %w", err)
	}
	return func() {
		releaseConversationFileExclusive(file)
		_ = file.Close()
		removeConversationLockIfOwner(lockPath, owner)
		notifyConversationFileLockWaiters(lockPath)
	}, nil
}

func registerConversationFileLockWaiter(lockPath string) chan struct{} {
	key := filepath.Clean(lockPath)
	waiter := make(chan struct{}, 1)
	conversationFileLockWaitMu.Lock()
	conversationFileLockWaiters[key] = append(conversationFileLockWaiters[key], waiter)
	conversationFileLockWaitMu.Unlock()
	return waiter
}

func unregisterConversationFileLockWaiter(lockPath string, waiter chan struct{}) {
	key := filepath.Clean(lockPath)
	conversationFileLockWaitMu.Lock()
	waiters := conversationFileLockWaiters[key]
	for index := len(waiters) - 1; index >= 0; index-- {
		if waiters[index] == waiter {
			waiters = append(waiters[:index], waiters[index+1:]...)
			break
		}
	}
	if len(waiters) == 0 {
		delete(conversationFileLockWaiters, key)
	} else {
		conversationFileLockWaiters[key] = waiters
	}
	conversationFileLockWaitMu.Unlock()
}

func notifyConversationFileLockWaiters(lockPath string) {
	key := filepath.Clean(lockPath)
	conversationFileLockWaitMu.Lock()
	waiters := append([]chan struct{}(nil), conversationFileLockWaiters[key]...)
	conversationFileLockWaitMu.Unlock()
	for _, waiter := range waiters {
		select {
		case waiter <- struct{}{}:
		default:
		}
	}
}

func waitForConversationFileLockRelease(lockPath string, timeout time.Duration) bool {
	if timeout <= 0 {
		return false
	}
	waiter := registerConversationFileLockWaiter(lockPath)
	defer unregisterConversationFileLockWaiter(lockPath, waiter)
	timer := time.NewTimer(timeout)
	defer timer.Stop()
	select {
	case <-waiter:
		return true
	case <-timer.C:
		return false
	}
}

func conversationLockIsStale(lockPath string) (bool, error) {
	info, err := os.Stat(lockPath)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return true, nil
		}
		return false, err
	}
	mtimeStale := time.Since(info.ModTime()) > conversationLockStaleAfter
	pid := readConversationLockPID(lockPath)
	if pid <= 0 {
		// 锁里没有 PID（旧格式/损坏）：mtime 是唯一可用信号。
		return time.Since(info.ModTime()) > legacyConversationLockStaleAfter, nil
	}
	if pid == os.Getpid() {
		if lockCreatedBeforeCurrentProcess(lockPath, info.ModTime()) {
			return true, nil
		}
		// 本进程创建的锁：永不因 mtime 超时回收（一次持锁 30 分钟的活操作
		// 不能被自己拆掉，否则会出现两个 goroutine 并发读改写同一文件）。
		return false, nil
	}
	// 别的进程持锁：先看 PID 是否存活，再用锁里的 created_at 与目标进程的
	// 实际启动时间交叉验证，防止 Windows/Unix 上的 PID 复用导致孤儿锁
	// 被误判为「仍被持有」（原持有者已死、PID 被新进程复用是最常见的场景）。
	//
	// 注意顺序：mtime 超时不再先于 PID 验证直接判死——那会把持锁超 30 分钟
	// 的存活进程误拆。只有 PID 验证不可用（拿不到启动时间/created_at）时，
	// mtime 才作为兜底超时。
	if stale, verified := otherProcessLockIsStale(pid, lockPath); verified {
		return stale, nil
	}
	return mtimeStale, nil
}

// conversationLockProcessStartTolerance 允许的时钟/调度抖动容差。当目标进程的
// 实际启动时间晚于锁记录的 created_at 超过该容差时，判定该 PID 是锁创建之后
// 才启动的新进程（即 PID 复用），原持锁者已不存在 → 孤儿锁。
const conversationLockProcessStartTolerance = 5 * time.Second

// otherProcessLockIsStale 判断「另一个 PID 持有的锁」是否已是孤儿锁。
// 第二个返回值表示判定是否经过交叉验证：
//   - PID 不存在 → 孤儿锁（已验证）。
//   - PID 存在但读不到启动时间（非 Linux 的 /proc、或权限不足拿不到 GetProcessTimes）
//     → 无法交叉验证（未验证），由调用方的 mtime 兜底决定。
//   - PID 存在且能拿到启动时间 → 若该进程是【在锁创建之后】才启动的，说明这是
//     PID 复用后的新进程，原持锁者已死 → 孤儿锁（已验证）；否则视为原持锁者仍在，
//     锁有效（已验证：持有者存活，mtime 超时也不回收）。
func otherProcessLockIsStale(pid int, lockPath string) (bool, bool) {
	startedAt, alive := processStartTime(pid)
	if !alive {
		return true, true
	}
	if startedAt.IsZero() {
		// 拿不到启动时间，无法排除 PID 复用，交回调用方用 mtime 兜底。
		return false, false
	}
	createdAt := readConversationLockCreatedAt(lockPath)
	if createdAt.IsZero() {
		// 锁里没有 created_at（旧格式/损坏），无法做复用交叉验证。
		return false, false
	}
	// 进程启动时间晚于锁创建时刻（含容差）→ PID 复用 → 孤儿锁。
	return startedAt.After(createdAt.Add(conversationLockProcessStartTolerance)), true
}

func lockCreatedBeforeCurrentProcess(lockPath string, modTime time.Time) bool {
	startedAt := conversationLockProcessStartedAt.Add(-time.Second)
	if createdAt := readConversationLockCreatedAt(lockPath); !createdAt.IsZero() {
		return createdAt.Before(startedAt)
	}
	return !modTime.IsZero() && modTime.Before(startedAt)
}

func readConversationLockPID(lockPath string) int {
	pid, _, _ := readConversationLockMetadata(lockPath)
	return pid
}

func readConversationLockCreatedAt(lockPath string) time.Time {
	_, createdAt, _ := readConversationLockMetadata(lockPath)
	return createdAt
}

func readConversationLockOwner(lockPath string) string {
	_, _, owner := readConversationLockMetadata(lockPath)
	return owner
}

func readConversationLockMetadata(lockPath string) (int, time.Time, string) {
	body, err := os.ReadFile(lockPath)
	if err != nil {
		return 0, time.Time{}, ""
	}
	var pid int
	var createdAt time.Time
	var owner string
	for _, line := range strings.Split(string(body), "\n") {
		key, value, ok := strings.Cut(strings.TrimSpace(line), "=")
		if !ok {
			continue
		}
		switch strings.TrimSpace(key) {
		case "pid":
			parsedPID, err := strconv.Atoi(strings.TrimSpace(value))
			if err == nil && parsedPID > 0 {
				pid = parsedPID
			}
		case "created_at":
			parsedCreatedAt, err := time.Parse(time.RFC3339Nano, strings.TrimSpace(value))
			if err == nil {
				createdAt = parsedCreatedAt
			}
		case "owner":
			owner = strings.TrimSpace(value)
		}
	}
	return pid, createdAt, owner
}

func conversationLockOwnerToken() string {
	return fmt.Sprintf("%d-%d", os.Getpid(), time.Now().UnixNano())
}

func removeConversationLockIfOwner(lockPath string, owner string) {
	if strings.TrimSpace(owner) != "" {
		currentOwner := readConversationLockOwner(lockPath)
		if currentOwner != "" && currentOwner != owner {
			return
		}
	}
	_ = os.Remove(lockPath)
}

func processLooksAlive(pid int) bool {
	if pid <= 0 {
		return false
	}
	if pid == os.Getpid() {
		return true
	}
	return processExists(pid)
}

func syncDirectory(path string) error {
	if runtime.GOOS == "windows" {
		return nil
	}
	dir, err := os.Open(path)
	if err != nil {
		return err
	}
	defer dir.Close()
	return dir.Sync()
}
