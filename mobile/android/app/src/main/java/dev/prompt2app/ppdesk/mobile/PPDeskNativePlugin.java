// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端本地插件：远控进行中保持亮屏；安卓 17（API 37）起连局域网里的电脑要「本地网络」权限。
// JS 侧见 mobile/src/platform/index.js（registerPlugin('PPDeskNative')）。以后做 iOS 时在 iOS 工程里实现同名方法。
package dev.prompt2app.ppdesk.mobile;

import android.graphics.Color;
import android.graphics.drawable.ColorDrawable;
import android.os.Build;
import android.view.View;
import android.view.WindowManager;
import com.getcapacitor.JSObject;
import com.getcapacitor.PermissionState;
import com.getcapacitor.Plugin;
import com.getcapacitor.PluginCall;
import com.getcapacitor.PluginMethod;
import com.getcapacitor.annotation.CapacitorPlugin;
import com.getcapacitor.annotation.Permission;
import com.getcapacitor.annotation.PermissionCallback;

@CapacitorPlugin(
    name = "PPDeskNative",
    permissions = { @Permission(alias = "localNetwork", strings = { "android.permission.ACCESS_LOCAL_NETWORK" }) }
)
public class PPDeskNativePlugin extends Plugin {

    /** 安卓 17 起才有 ACCESS_LOCAL_NETWORK；更早的系统不需要这个权限 */
    private static final int API_LOCAL_NETWORK = 37;

    @PluginMethod
    public void setKeepAwake(PluginCall call) {
        final boolean on = Boolean.TRUE.equals(call.getBoolean("on", false));
        getActivity().runOnUiThread(() -> {
            if (on) getActivity().getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            else getActivity().getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            call.resolve();
        });
    }

    /** 窗口底色（系统栏区域露出来的颜色）：远程画面时黑色，主界面与页面背景一致 */
    @PluginMethod
    public void setWindowColor(PluginCall call) {
        final int color;
        try {
            color = Color.parseColor(call.getString("color", "#000000"));
        } catch (IllegalArgumentException e) {
            call.reject("颜色格式不对");
            return;
        }
        getActivity().runOnUiThread(() -> {
            // 系统栏 / 刘海让出的边距可能露出窗口背景、内容区或 WebView 外层，都涂上
            getActivity().getWindow().setBackgroundDrawable(new ColorDrawable(color));
            getActivity().getWindow().getDecorView().setBackgroundColor(color);
            View content = getActivity().findViewById(android.R.id.content);
            if (content != null) content.setBackgroundColor(color);
            if (getBridge().getWebView().getParent() instanceof View) ((View) getBridge().getWebView().getParent()).setBackgroundColor(color);
            call.resolve();
        });
    }

    /** 请求「本地网络」权限：拒绝也能连（走公网地址 / 中转），只是同一局域网里不能直连 */
    @PluginMethod
    public void requestLocalNetwork(PluginCall call) {
        if (Build.VERSION.SDK_INT < API_LOCAL_NETWORK || getPermissionState("localNetwork") == PermissionState.GRANTED) {
            resolveGranted(call, true);
            return;
        }
        requestPermissionForAlias("localNetwork", call, "localNetworkResult");
    }

    @PermissionCallback
    private void localNetworkResult(PluginCall call) {
        resolveGranted(call, getPermissionState("localNetwork") == PermissionState.GRANTED);
    }

    private void resolveGranted(PluginCall call, boolean granted) {
        JSObject r = new JSObject();
        r.put("granted", granted);
        call.resolve(r);
    }
}
