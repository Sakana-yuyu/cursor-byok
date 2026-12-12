package forwarder

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"cursor/internal/historymetrics"
	"cursor/internal/logger"
)

const (
	usageFileName          = "usage.json"
	usageFileSchemaVersion = 2
	usageRecentEventLimit  = 10_000

	usageEventKindProvider = "provider_call"
	usageEventKindTurn     = "turn_finalized"
	usageTurnStatusDone    = "completed"

	// 防抖批量写入配置
	usageWriteDebounceMs = 2000 // 2秒内的写入合并为一次
	usageWriteMaxBatch   = 50   // 或累积50个事件立即写入
	// 磁盘持续故障时 pending 的硬上限：溢出丢最旧的一半，防止无界增长拖垮内存。
	usagePendingEventsHardLimit = 10_000
)

type UsageFileStore struct {
	path string

	// 批量写入优化
	mu            sync.Mutex
	pendingEvents []usageFileEvent
	debounceTimer *time.Timer
}

type usageFileDocument struct {
	SchemaVersion int                       `json:"schema_version"`
	UpdatedAt     time.Time                 `json:"updated_at"`
	Totals        usageFileTotals           `json:"totals"`
	Daily         []usageFileDaily          `json:"daily"`
	RecentEvents  []usageFileEvent          `json:"recent_events"`
	EventIndex    map[string]usageFileEvent `json:"-"`
}

type usageFileTotals struct {
	ProviderCalls     int64 `json:"provider_calls"`
	TurnsTotal        int64 `json:"turns_total"`
	ValidTurnsTotal   int64 `json:"valid_turns_total"`
	InvalidTurnsTotal int64 `json:"invalid_turns_total"`
	InputTokens       int64 `json:"input_tokens"`
	OutputTokens      int64 `json:"output_tokens"`
	CacheReadTokens   int64 `json:"cache_read_tokens"`
	CacheWriteTokens  int64 `json:"cache_write_tokens"`
	TotalTokens       int64 `json:"total_tokens"`
}

type usageFileDaily struct {
	Date              string `json:"date"`
	ProviderCalls     int64  `json:"provider_calls"`
	TurnsTotal        int64  `json:"turns_total"`
	ValidTurnsTotal   int64  `json:"valid_turns_total"`
	InvalidTurnsTotal int64  `json:"invalid_turns_total"`
	InputTokens       int64  `json:"input_tokens"`
	OutputTokens      int64  `json:"output_tokens"`
	CacheReadTokens   int64  `json:"cache_read_tokens"`
	CacheWriteTokens  int64  `json:"cache_write_tokens"`
	TotalTokens       int64  `json:"total_tokens"`
}

type usageFileEvent struct {
	SpendCleared     bool      `json:"spend_cleared,omitempty"`
	EventID          string    `json:"event_id"`
	Kind             string    `json:"kind,omitempty"`
	Status           string    `json:"status,omitempty"`
	At               time.Time `json:"at"`
	Model            string    `json:"model,omitempty"`
	Role             string    `json:"role,omitempty"`
	ParentModel      string    `json:"parent_model,omitempty"`
	LogicalModel     string    `json:"logical_model,omitempty"`
	ProviderModel    string    `json:"provider_model,omitempty"`
	ModelGroupID     string    `json:"model_group_id,omitempty"`
	TaskID           string    `json:"task_id,omitempty"`
	ExecutionMode    string    `json:"execution_mode,omitempty"`
	SupervisorModel  string    `json:"supervisor_model,omitempty"`
	ReviewerModel    string    `json:"reviewer_model,omitempty"`
	Provider         string    `json:"provider,omitempty"`
	BaseURL          string    `json:"base_url,omitempty"`
	GroupName        string    `json:"group_name,omitempty"`
	ErrorCode        string    `json:"error_code,omitempty"`
	Degraded         string    `json:"degraded,omitempty"`
	TTFTMS           int64     `json:"ttft_ms,omitempty"`
	DurationMS       int64     `json:"duration_ms,omitempty"`
	InputTokens      int64     `json:"input_tokens"`
	OutputTokens     int64     `json:"output_tokens"`
	CacheReadTokens  int64     `json:"cache_read_tokens"`
	CacheWriteTokens int64     `json:"cache_write_tokens"`
	TotalTokens      int64     `json:"total_tokens"`
	UsagePresent     bool      `json:"usage_present"`
}

type usageFileDelta struct {
	providerCalls     int64
	turnsTotal        int64
	validTurnsTotal   int64
	invalidTurnsTotal int64
	inputTokens       int64
	outputTokens      int64
	cacheReadTokens   int64
	cacheWriteTokens  int64
	totalTokens       int64
}

func NewUsageFileStore(historyRoot string) *UsageFileStore {
	return &UsageFileStore{path: filepath.Join(strings.TrimSpace(historyRoot), usageFileName)}
}

func (store *UsageFileStore) UpsertEvent(event usageFileEvent) error {
	if store == nil || strings.TrimSpace(store.path) == "" {
		return nil
	}
	event.EventID = strings.TrimSpace(event.EventID)
	if event.EventID == "" {
		return nil
	}
	event.Kind = normalizeUsageEventKind(event.Kind)
	event.Status = strings.TrimSpace(event.Status)
	if event.At.IsZero() {
		event.At = time.Now().UTC()
	} else {
		event.At = event.At.UTC()
	}
	event.InputTokens = nonNegativeInt64(event.InputTokens)
	event.OutputTokens = nonNegativeInt64(event.OutputTokens)
	event.CacheReadTokens = nonNegativeInt64(event.CacheReadTokens)
	event.CacheWriteTokens = nonNegativeInt64(event.CacheWriteTokens)
	event.TotalTokens = event.InputTokens + event.OutputTokens + event.CacheReadTokens + event.CacheWriteTokens

	// 批量写入优化：将事件加入 pending 队列，防抖后统一写入
	store.mu.Lock()
	defer store.mu.Unlock()

	// 同一 EventID 只保留最后一次写入，并移到队尾，避免重复占用批量额度。
	for index, pending := range store.pendingEvents {
		if pending.EventID == event.EventID {
			copy(store.pendingEvents[index:], store.pendingEvents[index+1:])
			store.pendingEvents = store.pendingEvents[:len(store.pendingEvents)-1]
			break
		}
	}
	store.pendingEvents = append(store.pendingEvents, event)

	// 磁盘持续故障时 pending 无上界增长会拖垮内存：超过硬上限丢最旧的一半并告警。
	// 正常路径防抖 2s / 批量上限都会及时清空，永远到不了这里。
	if len(store.pendingEvents) >= usagePendingEventsHardLimit {
		dropped := len(store.pendingEvents) - usagePendingEventsHardLimit/2
		logger.Errorf("forwarder usage pending overflow, dropping oldest events path=%s dropped=%d", store.path, dropped)
		store.pendingEvents = append(make([]usageFileEvent, 0, usagePendingEventsHardLimit), store.pendingEvents[dropped:]...)
	}

	// 达到批量上限立即写入
	if len(store.pendingEvents) >= usageWriteMaxBatch {
		return store.flushPendingEventsLocked()
	}

	// 否则启动/重置防抖定时器
	if store.debounceTimer != nil {
		store.debounceTimer.Stop()
	}
	store.debounceTimer = time.AfterFunc(time.Duration(usageWriteDebounceMs)*time.Millisecond, func() {
		store.mu.Lock()
		defer store.mu.Unlock()
		if err := store.flushPendingEventsLocked(); err != nil {
			logger.Errorf("forwarder usage debounce flush failed path=%s err=%v", store.path, err)
		}
	})

	return nil
}

// Flush 把防抖窗口内尚未落盘的 pending 事件立即写入磁盘，供服务关闭时调用。
// 失败时事件回填 pending 并返回错误（与防抖路径一致，不静默丢弃）。
func (store *UsageFileStore) Flush() error {
	if store == nil || strings.TrimSpace(store.path) == "" {
		return nil
	}
	store.mu.Lock()
	defer store.mu.Unlock()
	if store.debounceTimer != nil {
		store.debounceTimer.Stop()
		store.debounceTimer = nil
	}
	return store.flushPendingEventsLocked()
}

// flushPendingEventsLocked 批量写入所有 pending 事件（调用方必须已持有 store.mu）。
// 事件在写盘成功后才真正出队：锁竞争/磁盘抖动等任一步失败时回填 pending 并重挂
// 防抖定时器重试，避免整批 token/花费统计被静默丢弃（防抖回调本身只打日志）。
func (store *UsageFileStore) flushPendingEventsLocked() error {
	return store.saveUsageLocked(nil)
}

// ClearProviderSpend 只重置站点汇总，已入队的调用也在本次原子写入中处理。
func (store *UsageFileStore) ClearProviderSpend(scope historymetrics.ProviderSpendScope) error {
	if err := scope.Validate(); err != nil {
		return err
	}
	if store == nil || store.path == "" {
		return errors.New("用量存储不可用")
	}
	store.mu.Lock()
	defer store.mu.Unlock()
	return store.saveUsageLocked(&scope)
}

func (store *UsageFileStore) saveUsageLocked(clear *historymetrics.ProviderSpendScope) error {
	if len(store.pendingEvents) == 0 && clear == nil {
		return nil
	}

	events := store.pendingEvents
	restoreOnFailure := func() {
		if len(events) == 0 {
			return
		}
		store.pendingEvents = events
		if store.debounceTimer != nil {
			store.debounceTimer.Stop()
		}
		store.debounceTimer = time.AfterFunc(time.Duration(usageWriteDebounceMs)*time.Millisecond, func() {
			store.mu.Lock()
			defer store.mu.Unlock()
			if err := store.flushPendingEventsLocked(); err != nil {
				logger.Errorf("forwarder usage debounce flush failed path=%s err=%v", store.path, err)
			}
		})
	}

	if err := os.MkdirAll(filepath.Dir(store.path), 0o755); err != nil {
		restoreOnFailure()
		return fmt.Errorf("create usage directory: %w", err)
	}
	release, err := acquireConversationLock(store.path + ".lock")
	if err != nil {
		restoreOnFailure()
		return err
	}
	defer release()

	doc, err := readUsageFileDocument(store.path)
	if err != nil {
		restoreOnFailure()
		return err
	}
	if doc.EventIndex == nil {
		doc.EventIndex = make(map[string]usageFileEvent)
	}

	// 批量应用所有事件
	for _, event := range events {
		oldEvent, found := doc.EventIndex[event.EventID]
		if found {
			// 同一调用在结算时可能补写 token，沿用原先的清除标记。
			event.SpendCleared = oldEvent.SpendCleared
			applyUsageFileDelta(&doc, oldEvent.At, negateUsageFileDelta(usageFileEventDelta(oldEvent)))
		}
		applyUsageFileDelta(&doc, event.At, usageFileEventDelta(event))
		doc.RecentEvents = upsertRecentUsageEvent(doc.RecentEvents, event)
		if len(doc.RecentEvents) > usageRecentEventLimit {
			dropped := doc.RecentEvents[usageRecentEventLimit:]
			for _, item := range dropped {
				delete(doc.EventIndex, strings.TrimSpace(item.EventID))
			}
			doc.RecentEvents = doc.RecentEvents[:usageRecentEventLimit]
		}
		doc.EventIndex[event.EventID] = event
	}

	if clear != nil {
		changed := false
		for i := range doc.RecentEvents {
			e := &doc.RecentEvents[i]
			if !e.SpendCleared && historymetrics.IsProviderCall(e.Kind) && clear.Matches(e.At, e.GroupName, e.BaseURL, e.Provider) {
				e.SpendCleared = true
				changed = true
			}
		}
		if !changed && len(events) == 0 {
			return nil
		}
	}
	doc.UpdatedAt = time.Now().UTC()
	if err := writeJSONFileAtomic(store.path, doc); err != nil {
		restoreOnFailure()
		return err
	}
	store.pendingEvents = nil
	return nil
}

// Reset 清空所有用量统计：Totals、Daily、RecentEvents 全部归零。
// 在进程内锁和文件锁保护下停止延迟写入、丢弃 pending 事件并原子写入空文档。
func (store *UsageFileStore) Reset() error {
	if store == nil || strings.TrimSpace(store.path) == "" {
		return nil
	}

	store.mu.Lock()
	defer store.mu.Unlock()

	if store.debounceTimer != nil {
		store.debounceTimer.Stop()
		store.debounceTimer = nil
	}
	store.pendingEvents = nil

	if err := os.MkdirAll(filepath.Dir(store.path), 0o755); err != nil {
		return fmt.Errorf("create usage directory: %w", err)
	}
	release, err := acquireConversationLock(store.path + ".lock")
	if err != nil {
		return err
	}
	defer release()
	doc := usageFileDocument{
		SchemaVersion: usageFileSchemaVersion,
		UpdatedAt:     time.Now().UTC(),
		Daily:         make([]usageFileDaily, 0),
		RecentEvents:  make([]usageFileEvent, 0),
		EventIndex:    make(map[string]usageFileEvent),
	}
	return writeJSONFileAtomic(store.path, doc)
}

func (store *UsageFileStore) LookupEvent(needle string) (usageFileEvent, bool, error) {
	if store == nil || strings.TrimSpace(store.path) == "" {
		return usageFileEvent{}, false, nil
	}
	trimmed := strings.TrimSpace(needle)
	if trimmed == "" {
		return usageFileEvent{}, false, nil
	}
	// 读盘与 pending 合并必须处于同一锁窗口：否则旧 pending 快照可能
	// 覆盖快照后已更新并落盘的新值。Flush/Upsert/Reset 均使用此锁。
	store.mu.Lock()
	doc, err := readUsageFileDocument(store.path)
	if err != nil {
		store.mu.Unlock()
		return usageFileEvent{}, false, err
	}
	events := doc.EventIndex
	if events == nil {
		events = buildUsageEventIndex(doc.RecentEvents)
	}
	for _, event := range store.pendingEvents {
		events[event.EventID] = event
	}
	store.mu.Unlock()

	var aggregate usageFileEvent
	found := false
	matchAggregate := func(event usageFileEvent) {
		eventID := strings.TrimSpace(event.EventID)
		if eventID != trimmed && !strings.HasPrefix(eventID, trimmed+"::") {
			return
		}
		if !found {
			aggregate = usageFileEvent{EventID: trimmed, At: event.At}
			found = true
		}
		if event.At.After(aggregate.At) {
			aggregate.At = event.At
		}
		aggregate.InputTokens += nonNegativeInt64(event.InputTokens)
		aggregate.OutputTokens += nonNegativeInt64(event.OutputTokens)
		aggregate.CacheReadTokens += nonNegativeInt64(event.CacheReadTokens)
		aggregate.CacheWriteTokens += nonNegativeInt64(event.CacheWriteTokens)
		aggregate.TotalTokens += nonNegativeInt64(event.TotalTokens)
		aggregate.UsagePresent = aggregate.UsagePresent || event.UsagePresent
	}
	for _, event := range events {
		matchAggregate(event)
	}
	if found {
		return aggregate, true, nil
	}
	return usageFileEvent{}, false, nil
}

func readUsageFileDocument(path string) (usageFileDocument, error) {
	body, err := os.ReadFile(path)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return usageFileDocument{
				SchemaVersion: usageFileSchemaVersion,
				Daily:         make([]usageFileDaily, 0),
				RecentEvents:  make([]usageFileEvent, 0),
				EventIndex:    make(map[string]usageFileEvent),
			}, nil
		}
		return usageFileDocument{}, fmt.Errorf("read usage file: %w", err)
	}
	var doc usageFileDocument
	if err := json.Unmarshal(body, &doc); err != nil {
		return usageFileDocument{}, fmt.Errorf("decode usage file: %w", err)
	}
	if doc.SchemaVersion == 0 {
		doc.SchemaVersion = 1
	}
	doc.RecentEvents = trimRecentUsageEvents(doc.RecentEvents, usageRecentEventLimit)
	if len(doc.EventIndex) == 0 {
		doc.EventIndex = buildUsageEventIndex(doc.RecentEvents)
	}
	return doc, nil
}

func upsertRecentUsageEvent(items []usageFileEvent, event usageFileEvent) []usageFileEvent {
	event.EventID = strings.TrimSpace(event.EventID)
	if event.EventID == "" {
		return items
	}
	next := make([]usageFileEvent, 0, len(items)+1)
	next = append(next, event)
	for _, item := range items {
		if strings.TrimSpace(item.EventID) == event.EventID {
			continue
		}
		next = append(next, item)
	}
	return next
}

func trimRecentUsageEvents(items []usageFileEvent, limit int) []usageFileEvent {
	if limit <= 0 || len(items) <= limit {
		return items
	}
	return items[:limit]
}

func buildUsageEventIndex(items []usageFileEvent) map[string]usageFileEvent {
	index := make(map[string]usageFileEvent, len(items))
	for _, event := range items {
		event.EventID = strings.TrimSpace(event.EventID)
		if event.EventID == "" {
			continue
		}
		event.Kind = normalizeUsageEventKind(event.Kind)
		index[event.EventID] = event
	}
	return index
}

func normalizeUsageEventKind(kind string) string {
	switch strings.TrimSpace(kind) {
	case usageEventKindTurn:
		return usageEventKindTurn
	default:
		return usageEventKindProvider
	}
}

func usageFileEventDelta(event usageFileEvent) usageFileDelta {
	switch normalizeUsageEventKind(event.Kind) {
	case usageEventKindTurn:
		delta := usageFileDelta{turnsTotal: 1}
		if strings.TrimSpace(event.Status) == usageTurnStatusDone {
			delta.validTurnsTotal = 1
		} else {
			delta.invalidTurnsTotal = 1
		}
		return delta
	default:
		return usageFileDelta{
			providerCalls:    1,
			inputTokens:      nonNegativeInt64(event.InputTokens),
			outputTokens:     nonNegativeInt64(event.OutputTokens),
			cacheReadTokens:  nonNegativeInt64(event.CacheReadTokens),
			cacheWriteTokens: nonNegativeInt64(event.CacheWriteTokens),
			totalTokens:      nonNegativeInt64(event.TotalTokens),
		}
	}
}

func negateUsageFileDelta(value usageFileDelta) usageFileDelta {
	return usageFileDelta{
		providerCalls:     -value.providerCalls,
		turnsTotal:        -value.turnsTotal,
		validTurnsTotal:   -value.validTurnsTotal,
		invalidTurnsTotal: -value.invalidTurnsTotal,
		inputTokens:       -value.inputTokens,
		outputTokens:      -value.outputTokens,
		cacheReadTokens:   -value.cacheReadTokens,
		cacheWriteTokens:  -value.cacheWriteTokens,
		totalTokens:       -value.totalTokens,
	}
}

func applyUsageFileDelta(doc *usageFileDocument, at time.Time, delta usageFileDelta) {
	if doc == nil {
		return
	}
	doc.Totals.ProviderCalls = clampNonNegativeInt64(doc.Totals.ProviderCalls + delta.providerCalls)
	doc.Totals.TurnsTotal = clampNonNegativeInt64(doc.Totals.TurnsTotal + delta.turnsTotal)
	doc.Totals.ValidTurnsTotal = clampNonNegativeInt64(doc.Totals.ValidTurnsTotal + delta.validTurnsTotal)
	doc.Totals.InvalidTurnsTotal = clampNonNegativeInt64(doc.Totals.InvalidTurnsTotal + delta.invalidTurnsTotal)
	doc.Totals.InputTokens = clampNonNegativeInt64(doc.Totals.InputTokens + delta.inputTokens)
	doc.Totals.OutputTokens = clampNonNegativeInt64(doc.Totals.OutputTokens + delta.outputTokens)
	doc.Totals.CacheReadTokens = clampNonNegativeInt64(doc.Totals.CacheReadTokens + delta.cacheReadTokens)
	doc.Totals.CacheWriteTokens = clampNonNegativeInt64(doc.Totals.CacheWriteTokens + delta.cacheWriteTokens)
	doc.Totals.TotalTokens = clampNonNegativeInt64(doc.Totals.TotalTokens + delta.totalTokens)

	date := at.UTC().Format("2006-01-02")
	for index := range doc.Daily {
		if doc.Daily[index].Date != date {
			continue
		}
		applyUsageDailyDelta(&doc.Daily[index], delta)
		return
	}
	item := usageFileDaily{Date: date}
	applyUsageDailyDelta(&item, delta)
	doc.Daily = append(doc.Daily, item)
}

func applyUsageDailyDelta(item *usageFileDaily, delta usageFileDelta) {
	if item == nil {
		return
	}
	item.ProviderCalls = clampNonNegativeInt64(item.ProviderCalls + delta.providerCalls)
	item.TurnsTotal = clampNonNegativeInt64(item.TurnsTotal + delta.turnsTotal)
	item.ValidTurnsTotal = clampNonNegativeInt64(item.ValidTurnsTotal + delta.validTurnsTotal)
	item.InvalidTurnsTotal = clampNonNegativeInt64(item.InvalidTurnsTotal + delta.invalidTurnsTotal)
	item.InputTokens = clampNonNegativeInt64(item.InputTokens + delta.inputTokens)
	item.OutputTokens = clampNonNegativeInt64(item.OutputTokens + delta.outputTokens)
	item.CacheReadTokens = clampNonNegativeInt64(item.CacheReadTokens + delta.cacheReadTokens)
	item.CacheWriteTokens = clampNonNegativeInt64(item.CacheWriteTokens + delta.cacheWriteTokens)
	item.TotalTokens = clampNonNegativeInt64(item.TotalTokens + delta.totalTokens)
}

func clampNonNegativeInt64(value int64) int64 {
	if value < 0 {
		return 0
	}
	return value
}
