#!/bin/sh
# Test fixture for the ACP JSON-RPC handshake; exits on an unexpected frame.
set -eu
[ "$*" = 'acp --agent kira-chat --sandbox --disable-telemetry' ]
[ "$HOME" = "$PWD" ]
grep -q '^model: flash$' .agents/agents/kira-chat.md
grep -q '^tools: \[\]$' .agents/agents/kira-chat.md
grep -q 'Kira test persona' .agents/agents/kira-chat.md

expect() {
    IFS= read -r line
    for token in "$@"; do
        case "$line" in
            *"$token"*) ;;
            *) exit 1 ;;
        esac
    done
}

expect '"id":1' '"method":"initialize"'
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"promptCapabilities":{"image":true}}}}'

expect '"id":2' '"method":"session/new"' '"mcpServers":[]'
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"test-session"}}'

expect '"id":3' '"method":"session/prompt"' 'available_kira_tools' 'AQID' 'image/webp' 'previous_kira_tool_result' 'succeeded'
printf '%s\n' '{"jsonrpc":"2.0","id":"permission","method":"session/request_permission","params":{"sessionId":"test-session"}}'
expect '"id":"permission"' '"outcome":"cancelled"'

printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"other","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"ignore me"}}}}'
printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"test-session","update":{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"ignore private reasoning"}}}}'
printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"test-session","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"{\"text\":\"\",\"calls\":[{\"name\":\"message_send\",\"arguments\":{\"text\":\"one\"}},"}}}}'
printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"test-session","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"{\"name\":\"message_send\",\"arguments\":{\"text\":\"two\"}}]}"}}}}'
printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn","usage":{"inputTokens":25,"outputTokens":9}}}'
