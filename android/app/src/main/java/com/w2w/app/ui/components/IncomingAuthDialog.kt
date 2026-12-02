package com.w2w.app.ui.components

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.DialogProperties
import com.w2w.app.R
import com.w2w.app.host.PendingAuthRequest
import com.w2w.app.ui.theme.W2wDangerRed
import com.w2w.app.ui.theme.W2wSafeGreen

/**
 * Mandatory local physical confirmation dialog displaying peer identity and 4-digit SAS code
 * before any remote screen sharing or touch injection is permitted.
 */
@Composable
fun IncomingConnectionConfirmDialog(
    request: PendingAuthRequest,
    privacyMaskEnabled: Boolean = false,
    onApprove: () -> Unit,
    onReject: () -> Unit
) {
    val ctx = LocalContext.current
    val shownSource = if (privacyMaskEnabled) {
        PrivacyMaskUtils.maskIp(request.remoteAddress)
    } else {
        request.remoteAddress
    }

    AlertDialog(
        onDismissRequest = { /* Explicit Allow or Reject required */ },
        properties = DialogProperties(
            dismissOnBackPress = false,
            dismissOnClickOutside = false
        ),
        title = {
            Text(
                text = ctx.getString(R.string.confirm_dialog_title),
                fontWeight = FontWeight.Bold
            )
        },
        text = {
            Column(
                modifier = Modifier.fillMaxWidth(),
                horizontalAlignment = Alignment.CenterHorizontally
            ) {
                Text(
                    text = "${request.controllerName} (${request.controllerPlatform})",
                    style = MaterialTheme.typography.titleMedium,
                    fontWeight = FontWeight.SemiBold
                )
                Text(
                    text = ctx.getString(R.string.confirm_dialog_source, shownSource),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant
                )
                Spacer(modifier = Modifier.height(14.dp))
                Text(
                    text = ctx.getString(R.string.confirm_dialog_sas_hint),
                    style = MaterialTheme.typography.labelMedium
                )
                Spacer(modifier = Modifier.height(6.dp))
                Text(
                    text = request.sasCode,
                    style = MaterialTheme.typography.displayMedium,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.ExtraBold,
                    color = MaterialTheme.colorScheme.primary
                )
            }
        },
        confirmButton = {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedButton(
                    onClick = onReject,
                    colors = ButtonDefaults.outlinedButtonColors(contentColor = W2wDangerRed)
                ) {
                    Text(ctx.getString(R.string.confirm_dialog_reject))
                }
                Button(
                    onClick = onApprove,
                    colors = ButtonDefaults.buttonColors(containerColor = W2wSafeGreen)
                ) {
                    Text(ctx.getString(R.string.confirm_dialog_approve))
                }
            }
        }
    )
}
