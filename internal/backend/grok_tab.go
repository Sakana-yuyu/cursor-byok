package backend

import (
	"net/http"

	"google.golang.org/protobuf/proto"

	ai "cursor/gen/aiserverv1"
	"cursor/internal/backend/server"
)

// 启用官方服务时，原生补全已由代理直连。到达后端的请求不能再把编辑内容转给旧版补全服务。
func localGrokTab(ctx *server.Context) error {
	var body []byte
	switch ctx.Request.URL.Path {
	case "/aiserver.v1.AiService/CppConfig":
		var err error
		body, err = proto.Marshal(&ai.CppConfigResponse{IsOn: proto.Bool(false)})
		if err != nil {
			return err
		}
	case "/aiserver.v1.FileSyncService/FSConfig", "/aiserver.v1.FileSyncService/FSIsEnabledForUser",
		"/aiserver.v1.AiService/CppEditHistoryStatus", "/aiserver.v1.CppService/AvailableModels":
		// 这些请求的默认 protobuf 值表示关闭或空目录。
	case "/aiserver.v1.AiService/ReportAiCodeChangeMetrics", "/aiserver.v1.CppService/RecordCppFate":
		// 本机忽略补全统计，响应为协议要求的空消息。
	default:
		http.Error(ctx.Writer, "本地模式未开启文件同步或官方补全", http.StatusForbidden)
		return nil
	}
	ctx.Writer.Header().Set("Content-Type", "application/proto")
	_, err := ctx.Writer.Write(body)
	return err
}
