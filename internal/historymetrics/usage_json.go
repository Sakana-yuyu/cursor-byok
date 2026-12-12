package historymetrics

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"strings"
	"time"
)

type usageFileDocument struct {
	RecentEvents []usageFileEvent `json:"recent_events"`
	Totals       struct {
		ProviderCalls     int64 `json:"provider_calls"`
		TurnsTotal        int64 `json:"turns_total"`
		ValidTurnsTotal   int64 `json:"valid_turns_total"`
		InvalidTurnsTotal int64 `json:"invalid_turns_total"`
		InputTokens       int64 `json:"input_tokens"`
		OutputTokens      int64 `json:"output_tokens"`
		CacheReadTokens   int64 `json:"cache_read_tokens"`
		CacheWriteTokens  int64 `json:"cache_write_tokens"`
		TotalTokens       int64 `json:"total_tokens"`
	} `json:"totals"`
}

type usageFileEvent struct {
	SpendCleared     bool      `json:"spend_cleared,omitempty"`
	EventID          string    `json:"event_id"`
	Kind             string    `json:"kind"`
	Status           string    `json:"status"`
	At               time.Time `json:"at"`
	Model            string    `json:"model"`
	Role             string    `json:"role"`
	ParentModel      string    `json:"parent_model"`
	LogicalModel     string    `json:"logical_model"`
	ProviderModel    string    `json:"provider_model"`
	ModelGroupID     string    `json:"model_group_id"`
	TaskID           string    `json:"task_id"`
	ExecutionMode    string    `json:"execution_mode"`
	SupervisorModel  string    `json:"supervisor_model"`
	ReviewerModel    string    `json:"reviewer_model"`
	Provider         string    `json:"provider"`
	BaseURL          string    `json:"base_url"`
	GroupName        string    `json:"group_name"`
	ErrorCode        string    `json:"error_code"`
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

// LoadRecentRequestMetrics 返回 usage.json 中已记录的最近请求明细。
// limit <= 0 表示不限制条数。offset 表示跳过前 offset 条（按时间倒序，即跳过最新的 offset 条）。
// 请求明细只展示 provider_call 事件；turn_finalized 仅用于轮次聚合统计，不进明细列表，
// 否则同一轮会同时出现 provider_call + turn_finalized 两条记录（"两条明细" bug）。
func LoadRecentRequestMetrics(path string, limit int, offset int, includeCacheWrite bool, lookup *PriceLookup) ([]RequestMetric, error) {
	body, err := os.ReadFile(path)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return []RequestMetric{}, nil
		}
		return nil, fmt.Errorf("read usage file: %w", err)
	}
	var doc struct {
		RecentEvents []usageFileEvent `json:"recent_events"`
	}
	if err := json.Unmarshal(body, &doc); err != nil {
		return nil, fmt.Errorf("decode usage file: %w", err)
	}
	// 先过滤出 provider_call，再做分页，保证 count 与列表口径一致。
	providerEvents := make([]usageFileEvent, 0, len(doc.RecentEvents))
	for _, event := range doc.RecentEvents {
		if !IsProviderCall(event.Kind) {
			continue
		}
		providerEvents = append(providerEvents, event)
	}
	total := len(providerEvents)
	if offset < 0 {
		offset = 0
	}
	if offset >= total {
		return []RequestMetric{}, nil
	}
	available := total - offset
	if limit <= 0 || limit > available {
		limit = available
	}
	result := make([]RequestMetric, 0, limit)
	for _, event := range providerEvents[offset : offset+limit] {
		model := strings.TrimSpace(event.Model)
		provider := strings.TrimSpace(event.Provider)
		baseURL := strings.TrimSpace(event.BaseURL)
		cost, known, currency, pricingSource := lookup.Cost(model, provider, baseURL, event.InputTokens, event.OutputTokens, event.CacheReadTokens, event.CacheWriteTokens)
		result = append(result, RequestMetric{
			spendCleared:     event.SpendCleared,
			EventID:          strings.TrimSpace(event.EventID),
			Kind:             strings.TrimSpace(event.Kind),
			Status:           strings.TrimSpace(event.Status),
			At:               event.At,
			Model:            model,
			Role:             strings.TrimSpace(event.Role),
			ParentModel:      strings.TrimSpace(event.ParentModel),
			LogicalModel:     strings.TrimSpace(event.LogicalModel),
			ProviderModel:    strings.TrimSpace(event.ProviderModel),
			ModelGroupID:     strings.TrimSpace(event.ModelGroupID),
			TaskID:           strings.TrimSpace(event.TaskID),
			ExecutionMode:    strings.TrimSpace(event.ExecutionMode),
			SupervisorModel:  strings.TrimSpace(event.SupervisorModel),
			ReviewerModel:    strings.TrimSpace(event.ReviewerModel),
			Provider:         provider,
			BaseURL:          baseURL,
			GroupName:        strings.TrimSpace(event.GroupName),
			ErrorCode:        strings.TrimSpace(event.ErrorCode),
			Degraded:         strings.TrimSpace(event.Degraded),
			TTFTMS:           event.TTFTMS,
			DurationMS:       event.DurationMS,
			InputTokens:      event.InputTokens,
			OutputTokens:     event.OutputTokens,
			CacheReadTokens:  event.CacheReadTokens,
			CacheWriteTokens: event.CacheWriteTokens,
			TotalTokens:      event.TotalTokens,
			UsagePresent:     event.UsagePresent,
			CacheRate:        cacheRate(event.InputTokens, event.CacheReadTokens, event.CacheWriteTokens, includeCacheWrite),
			CostUSD:          cost,
			PricingKnown:     known,
			Currency:         currency,
			PricingSource:    pricingSource,
		})
	}
	return result, nil
}

// LoadRecentRequestCount 返回 usage.json 中 recent_events 的 provider_call 事件数，
// 与 LoadRecentRequestMetrics 口径一致（turn_finalized 不计入明细总数，避免分页错乱）。
func LoadRecentRequestCount(path string) (int, error) {
	body, err := os.ReadFile(path)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return 0, nil
		}
		return 0, fmt.Errorf("read usage file: %w", err)
	}
	var doc struct {
		RecentEvents []usageFileEvent `json:"recent_events"`
	}
	if err := json.Unmarshal(body, &doc); err != nil {
		return 0, fmt.Errorf("decode usage file: %w", err)
	}
	count := 0
	for _, event := range doc.RecentEvents {
		if IsProviderCall(event.Kind) {
			count++
		}
	}
	return count, nil
}

// LoadRecentTurnEvents 返回 usage.json 中 recent_events 的 turn_finalized 事件，
// 供按时间范围聚合轮次计数使用。turn_finalized 不进请求明细列表，与 provider_call 分离。
func LoadRecentTurnEvents(path string) ([]RequestMetric, error) {
	body, err := os.ReadFile(path)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return []RequestMetric{}, nil
		}
		return nil, fmt.Errorf("read usage file: %w", err)
	}
	var doc struct {
		RecentEvents []usageFileEvent `json:"recent_events"`
	}
	if err := json.Unmarshal(body, &doc); err != nil {
		return nil, fmt.Errorf("decode usage file: %w", err)
	}
	result := legacyGrokTurns(doc.RecentEvents)
	for _, event := range doc.RecentEvents {
		if !IsTurnFinalized(event.Kind) {
			continue
		}
		result = append(result, RequestMetric{
			EventID:      strings.TrimSpace(event.EventID),
			Kind:         strings.TrimSpace(event.Kind),
			Status:       strings.TrimSpace(event.Status),
			At:           event.At,
			UsagePresent: event.UsagePresent,
		})
	}
	return result, nil
}

// LoadRecentRequestDegradedCount 返回 usage.json 中 provider_call 事件的降级数，
// 供「请求明细」页展示跨分页的降级总数（与 LoadRecentRequestAbnormalCount 同口径：
// 仅统计 provider_call；degraded 只写在正常完成的调用上，异常行不计入）。
func LoadRecentRequestDegradedCount(path string) (int, error) {
	body, err := os.ReadFile(path)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return 0, nil
		}
		return 0, fmt.Errorf("read usage file: %w", err)
	}
	var doc struct {
		RecentEvents []usageFileEvent `json:"recent_events"`
	}
	if err := json.Unmarshal(body, &doc); err != nil {
		return 0, fmt.Errorf("decode usage file: %w", err)
	}
	count := 0
	for _, event := range doc.RecentEvents {
		if !IsProviderCall(event.Kind) {
			continue
		}
		if strings.TrimSpace(event.Degraded) != "" {
			count++
		}
	}
	return count, nil
}

// LoadRecentRequestAbnormalCount 返回 usage.json 中 provider_call 事件的全量异常数，
// 供「请求明细」页展示跨分页的异常总数。异常口径与前端 isAbnormalRow 一致：
// status 为 provider_error / no_usage，或无 usage 且 token 全 0。
func LoadRecentRequestAbnormalCount(path string) (int, error) {
	body, err := os.ReadFile(path)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return 0, nil
		}
		return 0, fmt.Errorf("read usage file: %w", err)
	}
	var doc struct {
		RecentEvents []usageFileEvent `json:"recent_events"`
	}
	if err := json.Unmarshal(body, &doc); err != nil {
		return 0, fmt.Errorf("decode usage file: %w", err)
	}
	count := 0
	for _, event := range doc.RecentEvents {
		if !IsProviderCall(event.Kind) {
			continue
		}
		if isAbnormalUsageEvent(event) {
			count++
		}
	}
	return count, nil
}

// isAbnormalUsageEvent 判断单个 provider_call 事件是否异常，与前端 isAbnormalRow 口径一致。
func isAbnormalUsageEvent(event usageFileEvent) bool {
	status := strings.TrimSpace(event.Status)
	if status == "provider_error" || status == "no_usage" {
		return true
	}
	if !event.UsagePresent {
		total := event.InputTokens + event.OutputTokens + event.CacheReadTokens + event.CacheWriteTokens
		return total == 0
	}
	return false
}

func LoadUsageSummary(path string, includeCacheWrite bool, lookup *PriceLookup) (Summary, error) {
	body, err := os.ReadFile(path)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return Summary{}, nil
		}
		return Summary{}, fmt.Errorf("read usage file: %w", err)
	}
	var doc usageFileDocument
	if err := json.Unmarshal(body, &doc); err != nil {
		return Summary{}, fmt.Errorf("decode usage file: %w", err)
	}
	totals := Totals{
		InputTokens:        doc.Totals.InputTokens,
		OutputTokens:       doc.Totals.OutputTokens,
		CacheReadTokens:    doc.Totals.CacheReadTokens,
		CacheWriteTokens:   doc.Totals.CacheWriteTokens,
		PromptTokensTotal:  doc.Totals.InputTokens + doc.Totals.CacheReadTokens + doc.Totals.CacheWriteTokens,
		RequestTokensTotal: doc.Totals.TotalTokens,
	}
	// 老文件可能只有明细。存在累计值时不能用被截断的最近明细代替。
	if doc.Totals.TurnsTotal == 0 {
		for _, event := range doc.RecentEvents {
			if IsTurnFinalized(event.Kind) {
				doc.Totals.TurnsTotal++
				if strings.TrimSpace(event.Status) == "completed" {
					doc.Totals.ValidTurnsTotal++
				} else {
					doc.Totals.InvalidTurnsTotal++
				}
			}
		}
	}
	recovered := int64(len(legacyGrokTurns(doc.RecentEvents)))
	doc.Totals.TurnsTotal += recovered
	doc.Totals.ValidTurnsTotal += recovered
	summary := Summary{
		ProviderCallsTotal: int(doc.Totals.ProviderCalls),
		TurnsTotal:         int(doc.Totals.TurnsTotal),
		ValidTurnsTotal:    int(doc.Totals.ValidTurnsTotal),
		InvalidTurnsTotal:  int(doc.Totals.InvalidTurnsTotal),
		RequestTokensTotal: totals.RequestTokensTotal,
		PromptTokensTotal:  totals.PromptTokensTotal,
		CacheReadTokens:    totals.CacheReadTokens,
		CacheWriteTokens:   totals.CacheWriteTokens,
		CacheHitRate:       cacheHitRateFromTotals(totals, includeCacheWrite),
	}
	if lookup != nil {
		if events, err := LoadRecentRequestMetrics(path, 0, 0, includeCacheWrite, lookup); err == nil {
			cost, currency := sumEventCost(events)
			summary.EstimatedCostUSD = cost
			summary.Currency = currency
		}
	}
	return summary, nil
}

// sumEventCost 汇总 provider_call 事件的已知成本。
// 只累计 USD（含空币种，视作 USD）：EstimatedCostUSD 字段语义是美元总额，
// 把 CNY 等其他币种的数值直接相加会得到无意义的和（SummarizeProviderSpend
// 按币种分桶是同仓库的既定口径）。
func sumEventCost(events []RequestMetric) (*float64, string) {
	var total float64
	found := false
	for _, event := range events {
		if !IsProviderCall(event.Kind) {
			continue
		}
		if event.CostUSD == nil {
			continue
		}
		if currency := strings.ToUpper(strings.TrimSpace(event.Currency)); currency != "" && currency != "USD" {
			continue
		}
		total += *event.CostUSD
		found = true
	}
	if !found {
		return nil, ""
	}
	return &total, "USD"
}

// ResetUsageFile 把指定路径的 usage.json 重置为空文档（Totals、Daily、RecentEvents 全部归零）。
// 通过原子写入实现，确保与 forwarder 进程内 UsageFileStore 的并发写入不冲突。
func ResetUsageFile(path string) error {
	if strings.TrimSpace(path) == "" {
		return errors.New("usage file path is empty")
	}
	if err := os.MkdirAll(filepathDir(path), 0o755); err != nil {
		return fmt.Errorf("create usage directory: %w", err)
	}
	empty := struct {
		SchemaVersion int             `json:"schema_version"`
		UpdatedAt     time.Time       `json:"updated_at"`
		Totals        json.RawMessage `json:"totals"`
		Daily         json.RawMessage `json:"daily"`
		RecentEvents  json.RawMessage `json:"recent_events"`
	}{
		SchemaVersion: 2,
		UpdatedAt:     time.Now().UTC(),
		Totals:        json.RawMessage(`{}`),
		Daily:         json.RawMessage(`[]`),
		RecentEvents:  json.RawMessage(`[]`),
	}
	body, err := json.MarshalIndent(empty, "", "  ")
	if err != nil {
		return fmt.Errorf("encode empty usage document: %w", err)
	}
	tmp := path + ".tmp"
	if err := os.WriteFile(tmp, body, 0o644); err != nil {
		return fmt.Errorf("write temp usage file: %w", err)
	}
	if err := os.Rename(tmp, path); err != nil {
		return fmt.Errorf("rename usage file: %w", err)
	}
	return nil
}

// filepathDir 返回 path 的目录部分，path 为空时返回 ".".
func filepathDir(path string) string {
	idx := strings.LastIndexByte(path, os.PathSeparator)
	if idx < 0 {
		return "."
	}
	if idx == 0 {
		return string(os.PathSeparator)
	}
	return path[:idx]
}
