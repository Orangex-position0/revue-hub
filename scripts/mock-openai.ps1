param(
    [int]$Port = 4010
)

$ErrorActionPreference = "Stop"

$listener = [System.Net.HttpListener]::new()
$prefix = "http://127.0.0.1:$Port/"
$listener.Prefixes.Add($prefix)
$listener.Start()

Write-Host "Mock OpenAI listening on $prefix"

function Write-Response {
    param(
        [System.Net.HttpListenerResponse]$Response,
        [int]$Status,
        [string]$ContentType,
        [string]$Body
    )

    $bytes = [System.Text.Encoding]::UTF8.GetBytes($Body)
    $Response.StatusCode = $Status
    $Response.ContentType = $ContentType
    $Response.ContentEncoding = [System.Text.Encoding]::UTF8
    $Response.ContentLength64 = $bytes.Length
    $Response.OutputStream.Write($bytes, 0, $bytes.Length)
    $Response.Close()
}

function Has-BearerToken {
    param([System.Net.HttpListenerRequest]$Request)

    $auth = $Request.Headers["Authorization"]
    return -not [string]::IsNullOrWhiteSpace($auth) -and $auth.StartsWith("Bearer ")
}

try {
    while ($listener.IsListening) {
        $context = $listener.GetContext()
        $request = $context.Request
        $response = $context.Response
        $path = $request.Url.AbsolutePath

        if ($request.HttpMethod -eq "GET" -and $path -eq "/v1/models") {
            Write-Response $response 200 "application/json" '{"object":"list","data":[{"id":"gpt-4o-mini","object":"model","owned_by":"mock-openai"}]}'
            continue
        }

        if ($request.HttpMethod -ne "POST" -or $path -ne "/v1/chat/completions") {
            Write-Response $response 404 "application/json" '{"error":{"message":"not_found","type":"invalid_request_error","code":"not_found"}}'
            continue
        }

        if (-not (Has-BearerToken $request)) {
            Write-Response $response 401 "application/json" '{"error":{"message":"invalid_api_key","type":"authentication_error","code":"invalid_api_key"}}'
            continue
        }

        $reader = [System.IO.StreamReader]::new($request.InputStream, $request.ContentEncoding)
        $rawBody = $reader.ReadToEnd()
        $body = $rawBody | ConvertFrom-Json
        $model = if ($body.model) { $body.model } else { "gpt-4o-mini" }

        if ($body.stream -eq $true) {
            $response.StatusCode = 200
            $response.ContentType = "text/event-stream"
            $chunks = @(
                "data: {`"id`":`"chatcmpl-mock`",`"object`":`"chat.completion.chunk`",`"choices`":[{`"index`":0,`"delta`":{`"content`":`"Hello`"}}]}`n`n",
                "data: {`"id`":`"chatcmpl-mock`",`"object`":`"chat.completion.chunk`",`"choices`":[{`"index`":0,`"delta`":{`"content`":`" from mock.`"}}]}`n`n",
                "data: [DONE]`n`n"
            )
            foreach ($chunk in $chunks) {
                $bytes = [System.Text.Encoding]::UTF8.GetBytes($chunk)
                $response.OutputStream.Write($bytes, 0, $bytes.Length)
                $response.OutputStream.Flush()
            }
            $response.Close()
            continue
        }

        $json = @{
            id = "chatcmpl-mock"
            object = "chat.completion"
            model = $model
            choices = @(
                @{
                    index = 0
                    message = @{
                        role = "assistant"
                        content = "Hello from mock OpenAI."
                    }
                    finish_reason = "stop"
                }
            )
            usage = @{
                prompt_tokens = 3
                completion_tokens = 4
                total_tokens = 7
            }
        } | ConvertTo-Json -Depth 8 -Compress

        Write-Response $response 200 "application/json" $json
    }
}
finally {
    $listener.Stop()
    $listener.Close()
}
