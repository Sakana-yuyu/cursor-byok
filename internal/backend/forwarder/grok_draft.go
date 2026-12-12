package forwarder

import (
	"context"
	"errors"
	"strings"
	"unicode"

	"connectrpc.com/connect"

	ai "cursor/gen/aiserverv1"
)

// 输入框每次修改都可能触发，草稿和候选标题只在本次请求内计算，不写入历史或调用模型。
func classifyDraft(ctx context.Context, req *connect.Request[ai.ClassifyDraftRequest]) (*connect.Response[ai.ClassifyDraftResponse], error) {
	if len(req.Msg.Candidates) > 2048 {
		return nil, connect.NewError(connect.CodeResourceExhausted, errors.New("草稿候选数量超出上限"))
	}
	draft := draftTerms(req.Msg.Draft)
	result := &ai.ClassifyDraftResponse{Model: "local-lexical-v1"}
	for _, c := range req.Msg.Candidates {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		text := c.GetText()
		if c.GetKind() == "connector" {
			text, _, _ = strings.Cut(text, " (")
		}
		label := draftTerms(text)
		hits := 0
		for word := range label {
			if draft[word] {
				hits++
			}
		}
		var probability float64
		if len(label) > 0 {
			probability = float64(hits) / float64(len(label))
		}
		result.Scores = append(result.Scores, &ai.ComposerDraftCandidateScore{Kind: c.GetKind(), Id: c.GetId(), Probability: probability})
		// 客户端用 0~1 区分新会话与已有项目，用 1~2 表示相关聊天的强度。
		switch c.GetKind() {
		case "project":
			result.Scope = max(result.Scope, probability)
		case "chat":
			result.Scope = max(result.Scope, 2*probability)
		}
	}
	return connect.NewResponse(result), nil
}

// 无空格的汉字按连续双字匹配，英文按完整单词匹配，防止 git 误选 GitHub。
func draftTerms(s string) map[string]bool {
	terms := make(map[string]bool)
	s = strings.ToLower(s)
	start := -1
	prev := rune(0)
	for i, r := range s {
		han := unicode.Is(unicode.Han, r)
		if !han && (unicode.IsLetter(r) || unicode.IsDigit(r)) {
			if start < 0 {
				start = i
			}
			prev = 0
			continue
		}
		if start >= 0 {
			terms[s[start:i]] = true
			start = -1
		}
		if han {
			if prev != 0 {
				terms[string([]rune{prev, r})] = true
			}
			prev = r
		} else {
			prev = 0
		}
	}
	if start >= 0 {
		terms[s[start:]] = true
	}
	return terms
}
