// SPDX-License-Identifier: AGPL-3.0-only
package dev.prompt2app.ppdesk.mobile;

import android.os.Build;
import android.os.Bundle;
import android.view.View;
import android.view.WindowManager;
import android.graphics.Color;
import androidx.activity.EdgeToEdge;
import androidx.activity.SystemBarStyle;
import com.getcapacitor.BridgeActivity;

public class MainActivity extends BridgeActivity {

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        // 本地插件（亮屏 / 本地网络权限）要在 Bridge 创建前注册
        registerPlugin(PPDeskNativePlugin.class);
        super.onCreate(savedInstanceState);
        // 页面里只有设备 ID 和验证码 / 固定密码，不需要自动填充；验证码框是密码框（见 mobile/src/input/code-field.js），
        // 不关的话系统自动填充服务可能提示「保存密码」，把验证码存进密码管理器
        getBridge().getWebView().setImportantForAutofill(View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS);
        // 系统栏不加半透明遮罩（默认浅色遮罩在横屏远程画面旁边会露出一条白边），图标颜色由 SystemBars 插件按页面切换
        EdgeToEdge.enable(this, SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT), SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT));
        // 横屏时刘海那一侧也归 App 画（远程画面区域外是黑色），不让系统在那里留一条浅色的空白
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            WindowManager.LayoutParams lp = getWindow().getAttributes();
            lp.layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS;
            getWindow().setAttributes(lp);
        }
    }
}
