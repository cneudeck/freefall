package io.github.colonelpanic8.freefall.tv

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch

sealed interface TvSetupState {
    data object Idle : TvSetupState

    data object Searching : TvSetupState

    data class Choose(
        val tvs: List<DiscoveredTv>,
    ) : TvSetupState

    data class Connecting(
        val name: String,
    ) : TvSetupState

    data class Waiting(
        val name: String,
        val secondsLeft: Int,
    ) : TvSetupState

    data class Failed(
        val message: String,
    ) : TvSetupState
}

/** Finding and pairing TVs. Every search and prompt starts from a tap in Freefall. */
class LgTvSetup internal constructor(
    private val scope: CoroutineScope,
    private val store: LgTvStore,
    private val search: suspend () -> List<DiscoveredTv>,
    private val pair: suspend (DiscoveredTv, (Int) -> Unit) -> PairedTv,
    private val onPaired: (PairedTv) -> Unit,
) {
    private val mutable = MutableStateFlow<TvSetupState>(TvSetupState.Idle)
    val state: StateFlow<TvSetupState> = mutable.asStateFlow()
    private var job: Job? = null

    fun find() =
        start(TvSetupState.Searching) {
            val found = search()
            when (found.size) {
                0 -> mutable.value = TvSetupState.Failed("No LG TV answered. Turn it on, join the same Wi-Fi, or enter its address.")
                1 -> connect(found.single())
                else -> mutable.value = TvSetupState.Choose(found)
            }
        }

    fun choose(tv: DiscoveredTv) = start(TvSetupState.Connecting(tv.name)) { connect(tv) }

    fun pairAddress(raw: String) {
        val address = parseTvAddress(raw)
        if (address == null) {
            cancel()
            mutable.value = TvSetupState.Failed("Enter the TV's IP address, such as 192.168.1.20.")
        } else {
            choose(DiscoveredTv("address:$address", "$UNNAMED$address)", address))
        }
    }

    fun fail(message: String) {
        cancel()
        mutable.value = TvSetupState.Failed(message)
    }

    fun cancel() {
        job?.cancel()
        job = null
        mutable.value = TvSetupState.Idle
    }

    private suspend fun connect(tv: DiscoveredTv) {
        mutable.value = TvSetupState.Connecting(tv.name)
        // A known TV with a new address keeps its key. The pinned certificate still has to match.
        val known = store.find(tv.id)?.takeIf { it.address != tv.address }?.copy(address = tv.address)
        val paired = known ?: pair(tv) { left -> mutable.value = TvSetupState.Waiting(tv.name, left) }
        store.save(paired)
        onPaired(paired)
        mutable.value = TvSetupState.Idle
    }

    private fun start(
        initial: TvSetupState,
        work: suspend () -> Unit,
    ) {
        job?.cancel()
        mutable.value = initial
        job =
            scope.launch {
                try {
                    work()
                } catch (error: CancellationException) {
                    throw error
                } catch (error: Exception) {
                    mutable.value = TvSetupState.Failed(error.message?.takeIf { it.isNotBlank() } ?: "Could not connect to the TV.")
                }
            }
    }
}
