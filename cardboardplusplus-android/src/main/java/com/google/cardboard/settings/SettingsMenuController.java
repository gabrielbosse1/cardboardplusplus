package com.google.cardboard.settings;

import android.app.AlertDialog;
import android.content.Context;
import android.os.Handler;
import android.os.Looper;
import android.text.InputType;
import android.view.MenuInflater;
import android.view.MenuItem;
import android.view.View;
import android.view.inputmethod.EditorInfo;
import android.widget.EditText;
import android.widget.PopupMenu;
import android.widget.Toast;
import com.google.cardboard.NativeBridge;
import com.google.cardboard.R;
import com.google.cardboard.core.DebugLog;
import com.google.cardboard.diagnostics.DiagnosticsCollector;
import java.io.File;
import java.io.IOException;
import java.net.InetAddress;

/**
 * Overflow menu controller handling viewer profile switching, PC IP override,
 * debug/structured diagnostics toggle, and redacted diagnostics export.
 */
public class SettingsMenuController implements PopupMenu.OnMenuItemClickListener {

    public static final String DIAGNOSTICS_FILENAME = "cbpp-diagnostics.json";

    private final View anchor;
    private final NativeBridge bridge;
    private final AppSettings appSettings;

    public SettingsMenuController(View anchor, NativeBridge bridge, AppSettings appSettings) {
        this.anchor = anchor;
        this.bridge = bridge;
        this.appSettings = appSettings;
    }

    public void show() {
        PopupMenu popup = new PopupMenu(anchor.getContext(), anchor);
        MenuInflater inflater = popup.getMenuInflater();
        inflater.inflate(R.menu.settings_menu, popup.getMenu());
        popup.setOnMenuItemClickListener(this);
        popup.show();
    }

    @Override
    public boolean onMenuItemClick(MenuItem item) {
        int id = item.getItemId();
        if (id == R.id.switch_viewer) {
            bridge.switchViewer();
            return true;
        }
        if (id == R.id.set_pc_ip) {
            showPcIpDialog();
            return true;
        }
        if (id == R.id.toggle_debug) {
            toggleDebugLogging();
            return true;
        }
        if (id == R.id.export_diagnostics) {
            exportRedactedDiagnosticsAsync();
            return true;
        }
        return false;
    }

    private void toggleDebugLogging() {
        boolean newState = !appSettings.isDebugLogging();
        appSettings.setDebugLogging(newState);
        DebugLog.setGlobalEnabled(newState);
        DiagnosticsCollector.getInstance().setEnabled(newState);
        Toast.makeText(
                        anchor.getContext(),
                        newState ? R.string.debug_on : R.string.debug_off,
                        Toast.LENGTH_SHORT)
                .show();
    }

    private void exportRedactedDiagnosticsAsync() {
        final Context appContext = anchor.getContext().getApplicationContext();
        final Handler uiHandler = new Handler(Looper.getMainLooper());
        Thread exportThread = new Thread(() -> {
            File target = new File(appContext.getCacheDir(), DIAGNOSTICS_FILENAME);
            try {
                DiagnosticsCollector.getInstance().exportToFile(target);
                uiHandler.post(() -> Toast.makeText(
                        appContext, R.string.diagnostics_exported, Toast.LENGTH_SHORT).show());
            } catch (IOException e) {
                uiHandler.post(() -> Toast.makeText(
                        appContext, R.string.diagnostics_export_failed, Toast.LENGTH_SHORT).show());
            }
        }, "CbppDiagExport");
        exportThread.setDaemon(true);
        exportThread.start();
    }

    private void showPcIpDialog() {
        Context context = anchor.getContext();
        EditText ipInput = new EditText(context);
        ipInput.setInputType(
                InputType.TYPE_CLASS_TEXT
                        | InputType.TYPE_TEXT_VARIATION_URI
                        | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        ipInput.setHint(R.string.pc_ip_hint);
        ipInput.setText(appSettings.getPcIp());
        ipInput.setSelectAllOnFocus(true);
        ipInput.setImeOptions(EditorInfo.IME_ACTION_DONE);
        new AlertDialog.Builder(context)
                .setTitle(R.string.pc_ip_dialog_title)
                .setView(ipInput)
                .setPositiveButton(
                        R.string.pc_ip_ok,
                        (dialog, which) -> {
                            String ip = ipInput.getText().toString().trim();
                            if (!ip.isEmpty() && !isValidIp(ip)) {
                                Toast.makeText(context, R.string.pc_ip_invalid, Toast.LENGTH_LONG).show();
                                return;
                            }
                            appSettings.setPcIp(ip);
                        })
                .setNegativeButton(R.string.pc_ip_cancel, null)
                .show();
    }

    static boolean isValidIp(String ip) {
        try {
            InetAddress.getByName(ip);
            return true;
        } catch (Exception e) {
            return false;
        }
    }
}
