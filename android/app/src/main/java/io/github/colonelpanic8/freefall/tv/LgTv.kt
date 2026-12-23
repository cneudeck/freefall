package io.github.colonelpanic8.freefall.tv

import io.github.colonelpanic8.freefall.auth.SecretStore
import io.github.colonelpanic8.freefall.auth.obj
import io.github.colonelpanic8.freefall.auth.str
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.addJsonObject
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.put
import java.io.IOException

data class DiscoveredTv(
    val id: String,
    val name: String,
    val address: String,
)

/** A TV that accepted Freefall. [certSha256] pins the self-signed certificate seen while pairing. */
data class PairedTv(
    val id: String,
    val name: String,
    val address: String,
    val clientKey: String,
    val certSha256: String,
) {
    override fun toString() = "PairedTv($name at $address)"
}

/** The TV answered and refused, so the request had no effect. */
class TvRejected(
    message: String,
) : Exception(message)

/** The link to the TV failed. When [sent] is true the TV may have acted on the request. */
open class TvConnectionLost(
    message: String,
    val sent: Boolean = false,
) : IOException(message)

class TvOff : TvConnectionLost("The TV is off or unreachable. Turn it on and check that your phone is on the same network.")

/** Paired TVs, kept encrypted because a client key controls the TV. */
class LgTvStore(
    private val secrets: SecretStore,
) {
    private val mutable = MutableStateFlow(load())
    val tvs: StateFlow<List<PairedTv>> = mutable.asStateFlow()

    fun find(id: String?): PairedTv? = tvs.value.firstOrNull { it.id == id }

    fun save(tv: PairedTv) = write(tvs.value.filterNot { it.id == tv.id || it.address == tv.address } + tv)

    fun forget(id: String) = write(tvs.value.filterNot { it.id == id })

    private fun write(tvs: List<PairedTv>) {
        if (tvs.isEmpty()) {
            secrets.clear(SECRET)
        } else {
            secrets.write(
                SECRET,
                buildJsonArray {
                    tvs.forEach { tv ->
                        addJsonObject {
                            put("id", tv.id)
                            put("name", tv.name)
                            put("address", tv.address)
                            put("client_key", tv.clientKey)
                            put("cert_sha256", tv.certSha256)
                        }
                    }
                }.toString(),
            )
        }
        mutable.value = tvs
    }

    private fun load(): List<PairedTv> {
        val stored = secrets.read(SECRET) ?: return emptyList()
        val entries = runCatching { Json.parseToJsonElement(stored) as JsonArray }.getOrNull() ?: return emptyList()
        return entries.mapNotNull { entry ->
            val tv = entry as? JsonObject ?: return@mapNotNull null
            PairedTv(
                id = tv.str("id") ?: return@mapNotNull null,
                name = tv.str("name") ?: return@mapNotNull null,
                address = tv.str("address") ?: return@mapNotNull null,
                clientKey = tv.str("client_key") ?: return@mapNotNull null,
                certSha256 = tv.str("cert_sha256") ?: return@mapNotNull null,
            )
        }
    }

    private companion object {
        const val SECRET = "webos.tvs"
    }
}

/** Accepts a bare host or IP address, optionally pasted as a URL or with the control port. */
internal fun parseTvAddress(raw: String): String? {
    val host =
        raw
            .trim()
            .substringAfter("://")
            .substringBefore('/')
            .substringBefore(':')
    return host.takeIf { it.isNotEmpty() && it.all { c -> c.isLetterOrDigit() || c == '.' || c == '-' } }
}

internal fun tvDisplayName(raw: String): String {
    val name =
        raw
            .trim()
            .removePrefix("[LG]")
            .trim()
            .removePrefix("webOS TV")
            .trim()
    return when {
        name.isEmpty() -> "LG TV"
        name.startsWith("LG", ignoreCase = true) -> name
        else -> "LG $name"
    }
}

internal fun JsonObject.payload(): JsonObject = obj("payload") ?: JsonObject(emptyMap())
