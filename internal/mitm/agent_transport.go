package mitm

import (
	"crypto/tls"
	"errors"
	"io"
	"net"
	"net/http"
	"net/http/httputil"
	"strings"
	"time"

	"github.com/elazarl/goproxy"
)

func isAgentAPIHost(authority string) bool {
	switch strings.TrimSuffix(strings.ToLower(authority), ":443") {
	case "api2.cursor.sh", "api2direct.cursor.sh":
		return true
	}
	return false
}

// goproxy 的 HTTP/2 路径会直接转发帧，无法按 RPC 分派。只将本地 Agent 的
// CONNECT 连接交给 net/http，在同一连接上协商 HTTP/2 或 HTTP/1.1。
func (s *ProxyServer) agentConnect(host string, action *goproxy.ConnectAction) *goproxy.ConnectAction {
	return &goproxy.ConnectAction{Action: goproxy.ConnectHijack, Hijack: func(_ *http.Request, conn net.Conn, ctx *goproxy.ProxyCtx) {
		s.runMu.RLock()
		server := s.agentServer
		s.runMu.RUnlock()
		if server == nil {
			conn.Close()
			return
		}
		cfg, err := action.TLSConfig(host, ctx)
		if err != nil {
			conn.Close()
			return
		}
		cfg.NextProtos = []string{"h2", "http/1.1"}
		if _, err = io.WriteString(conn, "HTTP/1.1 200 Connection Established\r\n\r\n"); err != nil {
			conn.Close()
			return
		}
		listener := &agentListener{conn: tls.Server(conn, cfg), addr: conn.LocalAddr()}
		if err = server.Serve(listener); !errors.Is(err, net.ErrClosed) {
			conn.Close()
		}
	}}
}

// 每个 CONNECT 只交付一次连接，交付后由同一个 http.Server 跟踪并在停服时关闭。
type agentListener struct {
	conn net.Conn
	addr net.Addr
}

func (l *agentListener) Accept() (net.Conn, error) {
	if l.conn == nil {
		return nil, net.ErrClosed
	}
	conn := l.conn
	l.conn = nil
	return conn, nil
}
func (l *agentListener) Addr() net.Addr { return l.addr }
func (l *agentListener) Close() error   { return nil }

func (s *ProxyServer) newAgentServer() *http.Server {
	var uploads grokBidiStreams
	protocols := new(http.Protocols)
	protocols.SetHTTP2(true)
	protocols.SetUnencryptedHTTP2(true)
	transport := &http.Transport{Protocols: protocols, IdleConnTimeout: 30 * time.Second}
	// 官方双向流在收到首帧前不会继续上传。Connect 与 gRPC 都要逐帧刷新，并保留尾部状态。
	official := &httputil.ReverseProxy{
		Transport: s.proxy.Tr, FlushInterval: -1,
		Rewrite: func(p *httputil.ProxyRequest) {
			p.Out.Body = p.In.Body
			p.Out.Header.Del(HeaderServerUpstreamURL)
		},
	}
	run := &httputil.ReverseProxy{
		Transport: transport, FlushInterval: -1,
		Rewrite: func(p *httputil.ProxyRequest) {
			p.SetURL(s.currentBaseEndpoint())
			// 双向流的读端必须可关闭。否则服务端先结束时，反向代理会一直等待客户端停止上传。
			p.Out.Body = p.In.Body
			p.Out.Header.Set(HeaderServerUpstreamURL, p.In.URL.String())
		},
	}
	return &http.Server{ReadHeaderTimeout: 10 * time.Second, IdleTimeout: 90 * time.Second, Handler: http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		// api2direct 可以承载目标为 api2 的调用，其余原生服务必须和 TLS 目标一致。
		if r.Host == "" && r.TLS != nil {
			r.Host = r.TLS.ServerName
		}
		allowed := isAgentAPIHost(r.Host) || grokAPIHost(r.Host) && r.TLS != nil && strings.EqualFold(strings.TrimSuffix(r.Host, ":443"), r.TLS.ServerName)
		if !allowed || r.Method == http.MethodConnect || r.URL.IsAbs() || r.URL.User != nil {
			http.Error(w, "invalid agent authority", http.StatusMisdirectedRequest)
			return
		}
		r.URL.Scheme, r.URL.Host = "https", r.Host
		local := s.routesCursorRelayLocally()
		forward, reply := s.grokOfficialRequest(r)
		if local && s.grokBuildMode() == "connected" {
			if release := uploads.subscribe(r, forward); release != nil {
				defer release()
			}
			if isBidiAppendRequest(r) && uploads.matches(r) {
				forward = true
			}
		}
		if local && forward && reply == grokOriginal {
			official.ServeHTTP(w, r)
			return
		}
		if (r.URL.Path == "/agent.v1.AgentService/Run" || r.URL.Path == "/aiserver.v1.InferenceService/RunInference") && local {
			if r.ProtoMajor != 2 {
				http.Error(w, "HTTP/2 required", http.StatusHTTPVersionNotSupported)
				return
			}
			run.ServeHTTP(w, r)
			return
		}
		s.proxy.ServeHTTP(w, r)
	})}
}
