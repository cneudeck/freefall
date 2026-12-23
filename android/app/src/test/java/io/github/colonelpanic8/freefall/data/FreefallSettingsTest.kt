package io.github.colonelpanic8.freefall.data

import android.content.Context
import android.content.ContextWrapper
import android.content.SharedPreferences
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Test

class FreefallSettingsTest {
    private val context = FakeContext()

    @Test
    fun `custom instructions survive a restart with outer whitespace trimmed`() {
        val settings = FreefallSettings(context)
        assertEquals("", settings.current.customInstructions)

        settings.setCustomInstructions("  \nReply in Spanish.\n\n  1. Open Clock\n")

        assertEquals("Reply in Spanish.\n\n  1. Open Clock", settings.state.value.customInstructions)
        assertEquals("Reply in Spanish.\n\n  1. Open Clock", FreefallSettings(context).current.customInstructions)
    }

    @Test
    fun `blank custom instructions remove the stored value`() {
        val settings = FreefallSettings(context)
        settings.setCustomInstructions("Ask before sending messages.")
        settings.setCustomInstructions(" \n\t ")

        assertEquals("", settings.current.customInstructions)
        assertEquals("", FreefallSettings(context).current.customInstructions)
        assertFalse(context.stored("freefall.settings").contains("custom_instructions"))
    }

    private class FakeContext : ContextWrapper(null) {
        private val files = mutableMapOf<String, FakePreferences>()

        fun stored(name: String): SharedPreferences = files.getOrPut(name, ::FakePreferences)

        override fun getApplicationContext(): Context = this

        override fun getSharedPreferences(
            name: String,
            mode: Int,
        ): SharedPreferences = stored(name)
    }

    private class FakePreferences : SharedPreferences {
        private val values = mutableMapOf<String, Any?>()

        override fun getAll(): Map<String, *> = values.toMap()

        override fun contains(key: String) = key in values

        override fun getString(
            key: String,
            defValue: String?,
        ) = values[key] as String? ?: defValue

        @Suppress("UNCHECKED_CAST")
        override fun getStringSet(
            key: String,
            defValues: Set<String>?,
        ) = values[key] as Set<String>? ?: defValues

        override fun getInt(
            key: String,
            defValue: Int,
        ) = values[key] as Int? ?: defValue

        override fun getLong(
            key: String,
            defValue: Long,
        ) = values[key] as Long? ?: defValue

        override fun getFloat(
            key: String,
            defValue: Float,
        ) = values[key] as Float? ?: defValue

        override fun getBoolean(
            key: String,
            defValue: Boolean,
        ) = values[key] as Boolean? ?: defValue

        override fun registerOnSharedPreferenceChangeListener(listener: SharedPreferences.OnSharedPreferenceChangeListener) = Unit

        override fun unregisterOnSharedPreferenceChangeListener(listener: SharedPreferences.OnSharedPreferenceChangeListener) = Unit

        override fun edit(): SharedPreferences.Editor = Editor()

        private inner class Editor : SharedPreferences.Editor {
            private val changes = mutableListOf<() -> Unit>()

            private fun change(block: () -> Unit) = apply { changes += block }

            override fun putString(
                key: String,
                value: String?,
            ) = change { values[key] = value }

            override fun putStringSet(
                key: String,
                values: Set<String>?,
            ) = change { this@FakePreferences.values[key] = values }

            override fun putInt(
                key: String,
                value: Int,
            ) = change { values[key] = value }

            override fun putLong(
                key: String,
                value: Long,
            ) = change { values[key] = value }

            override fun putFloat(
                key: String,
                value: Float,
            ) = change { values[key] = value }

            override fun putBoolean(
                key: String,
                value: Boolean,
            ) = change { values[key] = value }

            override fun remove(key: String) = change { values.remove(key) }

            override fun clear() = change { values.clear() }

            override fun commit(): Boolean {
                changes.forEach { it() }
                changes.clear()
                return true
            }

            override fun apply() {
                commit()
            }
        }
    }
}
