package io.github.colonelpanic8.freefall.tv

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext
import java.io.IOException
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket
import java.net.SocketTimeoutException
import java.net.URI

/** Finds LG TVs with one SSDP search. Runs only when the user asks. */
internal class LgTvDiscovery(
    private val group: InetSocketAddress = InetSocketAddress(InetAddress.getByName("239.255.255.250"), 1900),
    private val searchMillis: Long = 2_500L,
    /** Lets Android route the search over Wi-Fi when a VPN or mobile data is the default network. */
    private val prepare: (DatagramSocket) -> Unit = {},
) {
    suspend fun search(): List<DiscoveredTv> =
        withContext(Dispatchers.IO) {
            val replies = linkedMapOf<String, SsdpReply>()
            DatagramSocket().use { socket ->
                prepare(socket)
                socket.soTimeout = 250
                val query = SEARCH.toByteArray()
                val started = System.nanoTime()
                var sent = 0
                while (true) {
                    currentCoroutineContext().ensureActive()
                    val elapsed = (System.nanoTime() - started) / 1_000_000
                    if (elapsed >= searchMillis) break
                    // UDP is lossy, so ask twice.
                    if (sent < 2 && elapsed >= sent * 700L) {
                        socket.send(DatagramPacket(query, query.size, group))
                        sent++
                    }
                    val packet = DatagramPacket(ByteArray(4096), 4096)
                    try {
                        socket.receive(packet)
                    } catch (_: SocketTimeoutException) {
                        continue
                    }
                    val address = packet.address.hostAddress ?: continue
                    parseSsdpReply(String(packet.data, 0, packet.length), address)?.let { replies.putIfAbsent(it.id, it) }
                }
            }
            replies.values.map { reply ->
                currentCoroutineContext().ensureActive()
                val name = reply.location?.let(::friendlyName)?.let(::tvDisplayName)
                DiscoveredTv(reply.id, name ?: "$UNNAMED${reply.address})", reply.address)
            }
        }

    /** The description is plain HTTP, which Freefall's network policy blocks for its regular clients. */
    private fun friendlyName(location: URI): String? =
        try {
            Socket().use { socket ->
                socket.connect(InetSocketAddress(location.host, location.port), 800)
                socket.soTimeout = 800
                val path = location.rawPath.orEmpty().ifEmpty { "/" }
                socket.getOutputStream().write("GET $path HTTP/1.0\r\nHost: ${location.host}\r\n\r\n".toByteArray())
                val body = ByteArray(MAX_DESCRIPTION)
                var size = 0
                while (size < body.size) {
                    val read = socket.getInputStream().read(body, size, body.size - size)
                    if (read < 0) break
                    size += read
                    if ("</friendlyName>" in String(body, 0, size)) break
                }
                FRIENDLY_NAME
                    .find(String(body, 0, size))
                    ?.groupValues
                    ?.get(1)
                    ?.trim()
                    ?.take(60)
                    ?.ifEmpty { null }
            }
        } catch (_: IOException) {
            null
        }

    private companion object {
        const val MAX_DESCRIPTION = 64 * 1024
        val FRIENDLY_NAME = Regex("<friendlyName>([^<]*)</friendlyName>")
        const val SEARCH =
            "M-SEARCH * HTTP/1.1\r\n" +
                "HOST: 239.255.255.250:1900\r\n" +
                "MAN: \"ssdp:discover\"\r\n" +
                "MX: 1\r\n" +
                "ST: urn:lge-com:service:webos-second-screen:1\r\n\r\n"
    }
}

internal data class SsdpReply(
    val id: String,
    val address: String,
    val location: URI?,
)

internal fun parseSsdpReply(
    text: String,
    address: String,
): SsdpReply? {
    val headers =
        text
            .lineSequence()
            .drop(1)
            .filter { ':' in it }
            .associate { it.substringBefore(':').trim().lowercase() to it.substringAfter(':').trim() }
    if (!text.startsWith("HTTP/1.1 200") || "lge-com" !in headers["st"].orEmpty()) return null
    val id = headers["usn"]?.substringAfter("uuid:", "")?.substringBefore("::")?.takeIf { it.isNotEmpty() } ?: address
    // Only follow a description hosted by the device that replied.
    val location = headers["location"]?.let { runCatching { URI(it) }.getOrNull() }
    return SsdpReply(id, address, location?.takeIf { it.scheme == "http" && it.host == address && it.port > 0 })
}
