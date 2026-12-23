package io.github.colonelpanic8.freefall.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import io.github.colonelpanic8.freefall.data.SettingsSnapshot
import io.github.colonelpanic8.freefall.tv.DiscoveredTv
import io.github.colonelpanic8.freefall.tv.PairedTv
import io.github.colonelpanic8.freefall.tv.TvSetupState

internal class TvActions(
    val select: (String?) -> Unit,
    val find: () -> Unit,
    val choose: (DiscoveredTv) -> Unit,
    val pairAddress: (String) -> Unit,
    val cancel: () -> Unit,
    val forget: (String) -> Unit,
    val setToasts: (Boolean) -> Unit,
)

/** Chooses which screen Skydive controls. With no TV paired, one chip starts pairing. */
@Composable
internal fun TargetPicker(
    tvs: List<PairedTv>,
    tv: PairedTv?,
    setup: TvSetupState,
    actions: TvActions,
) {
    FlowRow(
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        FilterChip(selected = tv == null, onClick = { actions.select(null) }, label = { Text("This phone") })
        tvs.forEach {
            FilterChip(selected = it == tv, onClick = { actions.select(it.id) }, label = { Text(it.name) })
        }
        if (tvs.isEmpty()) {
            FilterChip(
                selected = false,
                enabled = setup is TvSetupState.Idle || setup is TvSetupState.Failed,
                onClick = actions.find,
                label = { Text("LG TV…") },
            )
        }
    }
    if (setup != TvSetupState.Idle) {
        BorderedCard { TvSetupContent(setup, actions) }
    }
}

@Composable
internal fun TvSettings(
    settings: SettingsSnapshot,
    tvs: List<PairedTv>,
    setup: TvSetupState,
    actions: TvActions,
) {
    val colors = MaterialTheme.colorScheme
    SectionLabel("LG TV")
    BorderedCard {
        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            if (tvs.isEmpty()) {
                Text(
                    "Control an LG webOS TV on your network from this phone. Skydive sees the TV’s picture while a session is running.",
                    style = MaterialTheme.typography.bodyMedium,
                    color = colors.onSurfaceVariant,
                )
            }
            tvs.forEach { tv ->
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Column(Modifier.weight(1f)) {
                        Text(tv.name, style = MaterialTheme.typography.titleMedium)
                        Text(tv.address, style = MaterialTheme.typography.bodyMedium, color = colors.onSurfaceVariant)
                    }
                    TextButton(onClick = { actions.forget(tv.id) }) { Text("Forget") }
                }
            }
            if (tvs.isNotEmpty()) {
                SettingSwitchRow(
                    title = "Show replies on the TV",
                    subtitle = "Brief notifications in addition to the phone",
                    checked = settings.tvToasts,
                    onCheckedChange = actions.setToasts,
                )
            }
            HorizontalDivider(color = colors.outlineVariant)
            if (setup == TvSetupState.Idle) {
                OutlinedButton(
                    onClick = actions.find,
                    shape = CircleShape,
                    border = BorderStroke(1.dp, colors.outlineVariant),
                ) {
                    Text(if (tvs.isEmpty()) "Find TV" else "Add another TV")
                }
            } else {
                TvSetupContent(setup, actions)
            }
        }
    }
}

@Composable
private fun TvSetupContent(
    setup: TvSetupState,
    actions: TvActions,
) {
    val colors = MaterialTheme.colorScheme
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        when (setup) {
            TvSetupState.Idle -> {
                Unit
            }

            TvSetupState.Searching -> {
                Progress("Looking for LG TVs…", null)
            }

            is TvSetupState.Connecting -> {
                Progress("Connecting to ${setup.name}…", null)
            }

            is TvSetupState.Waiting -> {
                Progress("Accept on your TV", "${setup.name} is showing a prompt. ${setup.secondsLeft} seconds left.")
            }

            is TvSetupState.Choose -> {
                Text("Choose a TV", style = MaterialTheme.typography.titleMedium)
                setup.tvs.forEach { tv ->
                    OutlinedButton(
                        onClick = { actions.choose(tv) },
                        shape = CircleShape,
                        border = BorderStroke(1.dp, colors.outlineVariant),
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Text("${tv.name} · ${tv.address}")
                    }
                }
            }

            is TvSetupState.Failed -> {
                Text(setup.message, style = MaterialTheme.typography.bodyMedium)
                AddressField(actions.pairAddress)
            }
        }
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End),
        ) {
            TextButton(onClick = actions.cancel) { Text(if (setup is TvSetupState.Failed) "Close" else "Cancel") }
            if (setup is TvSetupState.Failed) {
                Button(onClick = actions.find, shape = CircleShape) { Text("Search again") }
            }
        }
    }
}

@Composable
private fun Progress(
    title: String,
    detail: String?,
) {
    Row(
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        CircularProgressIndicator(modifier = Modifier.size(20.dp), strokeWidth = 2.dp)
        Column {
            Text(title, style = MaterialTheme.typography.titleMedium)
            if (detail != null) {
                Text(detail, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
    }
}

@Composable
private fun AddressField(onSubmit: (String) -> Unit) {
    var address by rememberSaveable { mutableStateOf("") }
    Row(
        modifier = Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        OutlinedTextField(
            value = address,
            onValueChange = { address = it },
            label = { Text("TV address") },
            singleLine = true,
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, imeAction = ImeAction.Go),
            keyboardActions = KeyboardActions(onGo = { onSubmit(address) }),
            modifier = Modifier.weight(1f),
        )
        TextButton(
            onClick = { onSubmit(address) },
            enabled = address.isNotBlank(),
            modifier = Modifier.heightIn(min = 48.dp),
        ) {
            Text("Pair")
        }
    }
}
