package io.github.colonelpanic8.freefall.tv

import android.content.ContextWrapper
import android.content.SharedPreferences
import io.github.colonelpanic8.freefall.auth.SecretStore
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.lang.reflect.Proxy

@OptIn(ExperimentalCoroutinesApi::class)
class LgTvSetupTest {
    private val secrets = MemorySecrets()
    private val store = LgTvStore(secrets)
    private val den = DiscoveredTv("uuid-den", "LG G5", "192.168.0.67")
    private val saved = PairedTv(den.id, den.name, "192.168.0.20", "key", "pin")

    @Test
    fun `a single TV pairs, is selected and is remembered`() =
        runTest {
            val selected = mutableListOf<String>()
            val setup =
                LgTvSetup(this, store, { listOf(den) }, { tv, waiting ->
                    waiting(60)
                    saved.copy(address = tv.address)
                }) { selected += it.id }
            setup.find()
            runCurrent()
            assertEquals(TvSetupState.Idle, setup.state.value)
            assertEquals(listOf(den.id), selected)
            assertEquals(listOf(saved.copy(address = den.address)), LgTvStore(secrets).tvs.value)
        }

    @Test
    fun `a paired TV that moved keeps its key and pin without a prompt`() =
        runTest {
            store.save(saved)
            LgTvSetup(this, store, { listOf(den) }, { _, _ -> error("prompted") }) {}.find()
            runCurrent()
            assertEquals(listOf(saved.copy(address = den.address)), store.tvs.value)
        }

    @Test
    fun `several TVs wait for a choice and cancelling a prompt saves nothing`() =
        runTest {
            val office = DiscoveredTv("uuid-office", "LG C4", "192.168.0.68")
            val setup =
                LgTvSetup(this, store, { listOf(den, office) }, { _, waiting ->
                    waiting(42)
                    awaitCancellation()
                }) {}
            setup.find()
            runCurrent()
            assertEquals(TvSetupState.Choose(listOf(den, office)), setup.state.value)
            setup.choose(office)
            runCurrent()
            assertEquals(TvSetupState.Waiting("LG C4", 42), setup.state.value)
            setup.cancel()
            runCurrent()
            assertEquals(TvSetupState.Idle, setup.state.value)
            assertTrue(store.tvs.value.isEmpty())
        }

    @Test
    fun `forgetting the last TV removes its key`() {
        store.save(saved)
        store.forget(saved.id)
        assertTrue(LgTvStore(secrets).tvs.value.isEmpty())
        assertTrue(secrets.values.isEmpty())
    }

    @Test
    fun `addresses accept what people paste`() {
        assertEquals("192.168.0.67", parseTvAddress(" 192.168.0.67 "))
        assertEquals("192.168.0.67", parseTvAddress("wss://192.168.0.67:3001/"))
        assertEquals("lgwebostv.local", parseTvAddress("lgwebostv.local"))
        assertNull(parseTvAddress("living room"))
        assertNull(parseTvAddress(""))
    }

    @Test
    fun `search replies keep the TV identity and only trust its own description`() {
        fun reply(location: String) =
            "HTTP/1.1 200 OK\r\nLocation: $location\r\n" +
                "USN: uuid:3f5f4b45::urn:lge-com:service:webos-second-screen:1\r\n" +
                "ST: urn:lge-com:service:webos-second-screen:1\r\n\r\n"
        val own = parseSsdpReply(reply("http://192.168.0.67:1498/"), "192.168.0.67")
        assertEquals("3f5f4b45", own?.id)
        assertEquals(1498, own?.location?.port)
        assertNull(parseSsdpReply(reply("http://10.0.0.1:80/"), "192.168.0.67")?.location)
        assertNull(parseSsdpReply("HTTP/1.1 200 OK\r\nST: upnp:rootdevice\r\n\r\n", "192.168.0.1"))
        assertEquals("LG OLED77G5WUA", tvDisplayName("[LG] webOS TV OLED77G5WUA"))
    }

    private class MemorySecrets : SecretStore(NoContext) {
        val values = mutableMapOf<String, String>()

        override fun read(name: String) = values[name]

        override fun write(
            name: String,
            value: String,
        ) {
            values[name] = value
        }

        override fun clear(name: String) {
            values.remove(name)
        }
    }

    private object NoContext : ContextWrapper(null) {
        override fun getApplicationContext() = this

        override fun getSharedPreferences(
            name: String,
            mode: Int,
        ) = Proxy.newProxyInstance(javaClass.classLoader, arrayOf(SharedPreferences::class.java)) { _, _, _ -> null } as SharedPreferences
    }
}
