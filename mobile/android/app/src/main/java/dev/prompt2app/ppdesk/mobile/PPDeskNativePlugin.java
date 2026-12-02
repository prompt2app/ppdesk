// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端本地插件：远控进行中保持亮屏；安卓 17（API 37）起连局域网里的电脑要「本地网络」权限；
// 远控画面的系统手势：左右边缘不当成「返回」手势（手势导航下从边上滑进来是在移动指针 / 拖窗口），隐藏的系统栏只临时滑出。
// JS 侧见 mobile/src/platform/index.js（registerPlugin('PPDeskNative')）。以后做 iOS 时在 iOS 工程里实现同名方法。
package dev.prompt2app.ppdesk.mobile;

import android.content.res.Configuration;
import android.graphics.Color;
import android.graphics.Rect;
import android.graphics.drawable.ColorDrawable;
import android.os.Build;
import android.view.View;
import android.view.Window;
import android.view.WindowManager;
import androidx.core.view.WindowCompat;
import androidx.core.view.WindowInsetsControllerCompat;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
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

    /** 最近一次设置的窗口底色（转屏后要重新涂，见 handleOnConfigurationChanged） */
    private Integer windowColor = null;

    /** 远控画面模式：左右边缘排除系统返回手势（setRemoteMode） */
    private boolean remoteMode = false;
    private View.OnLayoutChangeListener exclusionListener = null;
    /** 每条边排除的高度上限（系统每条边最多只认 200dp）与宽度（盖住返回手势的触发区，含用户调大的灵敏度） */
    private static final int EXCLUSION_MAX_HEIGHT_DP = 200;
    private static final int EXCLUSION_WIDTH_DP = 48;

    /**
     * 远控画面开 / 关：
     *  - 隐藏的状态栏 / 导航栏只在从边上滑时临时出现（BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE），不会一直停在画面上；
     *  - 左右边缘中部各 200dp 排除系统返回手势（setSystemGestureExclusionRects，安卓 10 起）：触控板模式从屏幕最左边往右滑移动指针、
     *    直接点按模式从边上拖窗口时，不再被系统当成「返回」（之前会中断拖动并弹出「断开连接？」）。
     * 回到主界面时清除，恢复系统默认。
     */
    @PluginMethod
    public void setRemoteMode(PluginCall call) {
        final boolean on = Boolean.TRUE.equals(call.getBoolean("on", false));
        getActivity().runOnUiThread(() -> {
            remoteMode = on;
            Window window = getActivity().getWindow();
            WindowInsetsControllerCompat c = WindowCompat.getInsetsController(window, window.getDecorView());
            c.setSystemBarsBehavior(on ? WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE : WindowInsetsControllerCompat.BEHAVIOR_DEFAULT);
            View webView = getBridge().getWebView();
            if (exclusionListener == null) {
                exclusionListener = (v, l, t, r, b, ol, ot, or, ob) -> updateGestureExclusion();
                webView.addOnLayoutChangeListener(exclusionListener);
            }
            updateGestureExclusion();
            JSObject res = new JSObject();
            res.put("rects", Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q ? webView.getSystemGestureExclusionRects().size() : 0);
            call.resolve(res);
        });
    }

    private void updateGestureExclusion() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return;
        View webView = getBridge().getWebView();
        if (!remoteMode) {
            webView.setSystemGestureExclusionRects(Collections.emptyList());
            return;
        }
        float density = getActivity().getResources().getDisplayMetrics().density;
        int w = webView.getWidth();
        int h = webView.getHeight();
        if (w <= 0 || h <= 0) return;
        int edge = Math.min(w / 4, Math.round(EXCLUSION_WIDTH_DP * density));
        int height = Math.min(h, Math.round(EXCLUSION_MAX_HEIGHT_DP * density));
        int top = (h - height) / 2; // 画面中部：手指最常从这里滑进来
        List<Rect> rects = new ArrayList<>();
        rects.add(new Rect(0, top, edge, top + height));
        rects.add(new Rect(w - edge, top, w, top + height));
        webView.setSystemGestureExclusionRects(rects);
    }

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
        windowColor = color;
        getActivity().runOnUiThread(() -> {
            applyWindowColor(color);
            call.resolve();
        });
    }

    private void applyWindowColor(int color) {
        // 系统栏 / 刘海让出的边距可能露出窗口背景、内容区或 WebView 外层，都涂上
        getActivity().getWindow().setBackgroundDrawable(new ColorDrawable(color));
        getActivity().getWindow().getDecorView().setBackgroundColor(color);
        View content = getActivity().findViewById(android.R.id.content);
        if (content != null) content.setBackgroundColor(color);
        if (getBridge().getWebView().getParent() instanceof View) ((View) getBridge().getWebView().getParent()).setBackgroundColor(color);
    }

    /**
     * 转屏（配置变化）时 Capacitor 自带的 SystemBars 插件会把 DecorView 背景重设成主题的 windowBackground（#fafafa），
     * 横屏远程画面时刘海那一侧就露出一条浅色边。等它设完（post 到下一轮）再涂回我们的颜色。
     */
    @Override
    protected void handleOnConfigurationChanged(Configuration newConfig) {
        super.handleOnConfigurationChanged(newConfig);
        final Integer color = windowColor;
        if (color == null) return;
        View decor = getActivity().getWindow().getDecorView();
        decor.post(() -> { if (color.equals(windowColor)) applyWindowColor(color); });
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
