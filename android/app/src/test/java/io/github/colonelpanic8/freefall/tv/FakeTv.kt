package io.github.colonelpanic8.freefall.tv

import io.github.colonelpanic8.freefall.auth.str
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonObject
import mockwebserver3.Dispatcher
import mockwebserver3.MockResponse
import mockwebserver3.MockWebServer
import mockwebserver3.RecordedRequest
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import okio.Buffer
import java.io.Closeable
import java.util.concurrent.CopyOnWriteArrayList

/** An offline TV speaking SSAP over TLS with its own self-signed certificate. */
internal class FakeTv : Closeable {
    val requests = CopyOnWriteArrayList<JsonObject>()
    val pointer = CopyOnWriteArrayList<String>()
    val registrations = CopyOnWriteArrayList<JsonObject>()
    private val sockets = CopyOnWriteArrayList<WebSocket>()

    @Volatile var accept = true

    @Volatile var standby = false

    /** Returns the reply payload, null for an SSAP error, or closes the socket itself. */
    @Volatile var answer: (uri: String, socket: WebSocket) -> String? = { _, _ -> "{\"returnValue\":true}" }

    private val server =
        MockWebServer().apply {
            val certificate = HeldCertificate.Builder().commonName("LG webOS TV").build()
            useHttps(
                HandshakeCertificates
                    .Builder()
                    .heldCertificate(certificate)
                    .build()
                    .sslSocketFactory(),
            )
            dispatcher =
                object : Dispatcher() {
                    override fun dispatch(request: RecordedRequest): MockResponse =
                        when (request.url.encodedPath) {
                            "/" -> MockResponse.Builder().webSocketUpgrade(control).build()
                            "/pointer" -> MockResponse.Builder().webSocketUpgrade(pointerSocket).build()
                            "/capture.jpg" -> MockResponse.Builder().body(Buffer().writeUtf8("jpeg")).build()
                            else -> MockResponse.Builder().code(404).build()
                        }
                }
            start()
        }

    val port: Int get() = server.port

    fun client(
        key: String? = KEY,
        pin: String? = null,
        replyTimeoutMillis: Long = 2_000,
    ) = SsapClient("localhost", key, pin, port, replyTimeoutMillis)

    fun uris() = requests.map { it.str("uri") }

    private val pointerSocket =
        object : WebSocketListener() {
            override fun onOpen(
                webSocket: WebSocket,
                response: Response,
            ) {
                sockets += webSocket
            }

            override fun onClosing(
                webSocket: WebSocket,
                code: Int,
                reason: String,
            ) {
                webSocket.close(code, null)
            }

            override fun onMessage(
                webSocket: WebSocket,
                text: String,
            ) {
                pointer += text
            }
        }

    private val control =
        object : WebSocketListener() {
            override fun onOpen(
                webSocket: WebSocket,
                response: Response,
            ) {
                sockets += webSocket
                if (standby) webSocket.close(1008, "Try Again Later (EWS)")
            }

            override fun onClosing(
                webSocket: WebSocket,
                code: Int,
                reason: String,
            ) {
                webSocket.close(code, null)
            }

            override fun onMessage(
                webSocket: WebSocket,
                text: String,
            ) {
                val message = Json.parseToJsonElement(text).jsonObject
                val id = message.str("id")
                if (message.str("type") == "register") {
                    registrations += message
                    if (message.payload().str("client-key") != KEY) {
                        webSocket.send("""{"type":"response","id":"$id","payload":{"pairingType":"PROMPT"}}""")
                        if (!accept) return
                    }
                    webSocket.send("""{"type":"registered","id":"$id","payload":{"client-key":"$KEY"}}""")
                    return
                }
                requests += message
                val uri = message.str("uri").orEmpty()
                val payload =
                    when {
                        uri.endsWith("getPointerInputSocket") -> """{"socketPath":"wss://localhost:$port/pointer"}"""

                        uri.endsWith(
                            "executeOneShot",
                        ) -> answer(uri, webSocket)?.let { """{"imageUri":"https://localhost:$port/capture.jpg"}""" }

                        uri.endsWith("getSystemInfo") -> """{"modelName":"OLED77G5WUA"}"""

                        else -> answer(uri, webSocket)
                    }
                webSocket.send(
                    if (payload == null) {
                        """{"type":"error","id":"$id","error":"500 Application error"}"""
                    } else {
                        """{"type":"response","id":"$id","payload":$payload}"""
                    },
                )
            }
        }

    override fun close() {
        sockets.forEach { it.close(1001, null) }
        server.close()
    }

    companion object {
        const val KEY = "saved-key"
    }
}
