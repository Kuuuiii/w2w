package com.w2w.app.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Clear
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.DeleteOutline
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Share
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.w2w.app.R
import com.w2w.app.log.AppLogger
import com.w2w.app.log.LogEntry
import com.w2w.app.log.LogLevel

private enum class LogFilterMode {
    ALL,
    INFO,
    WARN,
    ERROR
}

@Composable
fun LogsScreen(
    entries: List<LogEntry>,
    onClearLogs: () -> Unit,
    onExportText: (minLevel: LogLevel?, query: String?) -> String,
    onShowMessage: (String) -> Unit
) {
    val context = LocalContext.current
    var filterModeName by rememberSaveable { mutableStateOf(LogFilterMode.ALL.name) }
    val filterMode = remember(filterModeName) {
        runCatching { LogFilterMode.valueOf(filterModeName) }.getOrDefault(LogFilterMode.ALL)
    }
    var searchQuery by rememberSaveable { mutableStateOf("") }

    val selectedMinLevel = when (filterMode) {
        LogFilterMode.ALL -> null
        LogFilterMode.INFO -> LogLevel.INFO
        LogFilterMode.WARN -> LogLevel.WARN
        LogFilterMode.ERROR -> LogLevel.ERROR
    }

    val filteredEntries = remember(entries, filterMode, searchQuery) {
        val base = when (filterMode) {
            LogFilterMode.ALL -> AppLogger.filterEntries(entries, minLevel = null, query = searchQuery)
            LogFilterMode.INFO -> AppLogger.filterEntries(entries, minLevel = null, query = searchQuery)
                .filter { it.level == LogLevel.INFO }
            LogFilterMode.WARN -> AppLogger.filterEntries(entries, minLevel = LogLevel.WARN, query = searchQuery)
                .filter { it.level == LogLevel.WARN }
            LogFilterMode.ERROR -> AppLogger.filterEntries(entries, minLevel = LogLevel.ERROR, query = searchQuery)
        }
        base.asReversed()
    }

    val logFilePath = remember { AppLogger.logFilePath() }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(horizontal = 16.dp, vertical = 8.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp)
    ) {
        // Filter chips
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            val options = listOf(
                LogFilterMode.ALL to context.getString(R.string.logs_filter_all),
                LogFilterMode.INFO to context.getString(R.string.logs_filter_info),
                LogFilterMode.WARN to context.getString(R.string.logs_filter_warn),
                LogFilterMode.ERROR to context.getString(R.string.logs_filter_error)
            )
            options.forEach { (mode, label) ->
                FilterChip(
                    selected = filterMode == mode,
                    onClick = { filterModeName = mode.name },
                    label = { Text(label) }
                )
            }
        }

        // Search input
        OutlinedTextField(
            value = searchQuery,
            onValueChange = { searchQuery = it },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
            placeholder = { Text(context.getString(R.string.logs_search_placeholder)) },
            leadingIcon = { Icon(Icons.Default.Search, contentDescription = null) },
            trailingIcon = if (searchQuery.isNotEmpty()) {
                {
                    IconButton(onClick = { searchQuery = "" }) {
                        Icon(
                            Icons.Default.Clear,
                            contentDescription = context.getString(R.string.logs_cd_clear_search)
                        )
                    }
                }
            } else {
                null
            }
        )

        // Action buttons row
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            FilledTonalButton(
                onClick = {
                    val exported = if (filterMode == LogFilterMode.INFO || filterMode == LogFilterMode.WARN) {
                        filteredEntries.asReversed().joinToString("\n") { it.formatLine() }
                    } else {
                        onExportText(selectedMinLevel, searchQuery)
                    }
                    if (exported.isBlank()) {
                        onShowMessage(context.getString(R.string.msg_logs_empty_export))
                    } else {
                        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                        cm?.setPrimaryClip(ClipData.newPlainText("w2w_logs", exported))
                        onShowMessage(context.getString(R.string.msg_logs_copied))
                    }
                },
                modifier = Modifier.weight(1f),
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 8.dp)
            ) {
                Icon(Icons.Default.ContentCopy, contentDescription = null, modifier = Modifier.size(16.dp))
                Spacer(modifier = Modifier.width(6.dp))
                Text(
                    text = context.getString(R.string.logs_action_copy),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
            }

            FilledTonalButton(
                onClick = {
                    val exported = if (filterMode == LogFilterMode.INFO || filterMode == LogFilterMode.WARN) {
                        filteredEntries.asReversed().joinToString("\n") { it.formatLine() }
                    } else {
                        onExportText(selectedMinLevel, searchQuery)
                    }
                    if (exported.isBlank()) {
                        onShowMessage(context.getString(R.string.msg_logs_empty_export))
                    } else {
                        val shareIntent = Intent(Intent.ACTION_SEND).apply {
                            type = "text/plain"
                            putExtra(Intent.EXTRA_SUBJECT, context.getString(R.string.logs_share_subject))
                            putExtra(Intent.EXTRA_TEXT, exported)
                        }
                        runCatching {
                            context.startActivity(
                                Intent.createChooser(shareIntent, context.getString(R.string.logs_action_share))
                            )
                        }
                    }
                },
                modifier = Modifier.weight(1f),
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 8.dp)
            ) {
                Icon(Icons.Default.Share, contentDescription = null, modifier = Modifier.size(16.dp))
                Spacer(modifier = Modifier.width(6.dp))
                Text(
                    text = context.getString(R.string.logs_action_share),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
            }

            OutlinedButton(
                onClick = onClearLogs,
                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp)
            ) {
                Icon(Icons.Default.DeleteOutline, contentDescription = null, modifier = Modifier.size(16.dp))
                Spacer(modifier = Modifier.width(4.dp))
                Text(context.getString(R.string.logs_action_clear))
            }
        }

        // Log file path & count caption
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                text = if (logFilePath.isNotBlank()) {
                    context.getString(R.string.logs_file_path, logFilePath)
                } else {
                    ""
                },
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f)
            )
            Spacer(modifier = Modifier.width(8.dp))
            Text(
                text = context.getString(R.string.logs_count_caption, filteredEntries.size),
                style = MaterialTheme.typography.labelSmall,
                fontWeight = FontWeight.SemiBold,
                color = MaterialTheme.colorScheme.primary
            )
        }

        // Scrollable dark monospace log console
        Card(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f),
            shape = RoundedCornerShape(14.dp),
            colors = CardDefaults.cardColors(containerColor = Color(0xFF0F172A))
        ) {
            if (filteredEntries.isEmpty()) {
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(24.dp),
                    contentAlignment = Alignment.Center
                ) {
                    Column(horizontalAlignment = Alignment.CenterHorizontally) {
                        Text(
                            text = context.getString(R.string.logs_empty_title),
                            color = Color(0xFFE2E8F0),
                            style = MaterialTheme.typography.titleSmall,
                            fontWeight = FontWeight.SemiBold
                        )
                        Spacer(modifier = Modifier.height(6.dp))
                        Text(
                            text = context.getString(R.string.logs_empty_desc),
                            color = Color(0xFF94A3B8),
                            style = MaterialTheme.typography.bodySmall
                        )
                    }
                }
            } else {
                LazyColumn(
                    modifier = Modifier.fillMaxSize(),
                    contentPadding = PaddingValues(horizontal = 12.dp, vertical = 10.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    items(filteredEntries, key = { it.id }) { entry ->
                        LogEntryRow(entry = entry)
                        HorizontalDivider(color = Color(0xFF1E293B), thickness = 0.5.dp)
                    }
                }
            }
        }
    }
}

@Composable
private fun LogEntryRow(entry: LogEntry) {
    val levelColor = when (entry.level) {
        LogLevel.INFO -> Color(0xFF38BDF8)
        LogLevel.WARN -> Color(0xFFFBBF24)
        LogLevel.ERROR -> Color(0xFFF87171)
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(bottom = 4.dp)
    ) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp)
        ) {
            Text(
                text = entry.formatShortTime(),
                color = Color(0xFF64748B),
                fontFamily = FontFamily.Monospace,
                fontSize = 11.sp
            )
            Surface(
                color = levelColor.copy(alpha = 0.18f),
                shape = RoundedCornerShape(4.dp)
            ) {
                Text(
                    text = entry.level.shortName,
                    color = levelColor,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.Bold,
                    fontSize = 10.sp,
                    modifier = Modifier.padding(horizontal = 5.dp, vertical = 1.dp)
                )
            }
            Text(
                text = entry.tag,
                color = Color(0xFFCBD5E1),
                fontFamily = FontFamily.Monospace,
                fontWeight = FontWeight.SemiBold,
                fontSize = 11.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
        }
        Spacer(modifier = Modifier.height(2.dp))
        Text(
            text = entry.message,
            color = if (entry.level == LogLevel.ERROR) Color(0xFFFECACA) else Color(0xFFE2E8F0),
            fontFamily = FontFamily.Monospace,
            fontSize = 12.sp,
            lineHeight = 16.sp
        )
    }
}
