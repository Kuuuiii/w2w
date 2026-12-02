package com.w2w.app.i18n

import android.content.Context
import android.content.res.Configuration
import android.os.LocaleList
import androidx.annotation.StringRes
import java.util.Locale

/**
 * Supported in-app language options (persisted in SharedPreferences).
 */
enum class AppLanguage(val code: String) {
    SYSTEM("system"),
    EN("en"),
    ZH("zh"),
    JA("ja");

    fun toLocale(): Locale? = when (this) {
        SYSTEM -> null
        EN -> Locale.ENGLISH
        ZH -> Locale.SIMPLIFIED_CHINESE
        JA -> Locale.JAPANESE
    }

    companion object {
        fun fromCode(raw: String?): AppLanguage =
            entries.firstOrNull { it.code.equals(raw, ignoreCase = true) } ?: SYSTEM
    }
}

object LocaleHelper {
    private const val PREFS_NAME = "w2w_prefs"
    private const val KEY_APP_LANGUAGE = "app_language"

    fun loadSavedLanguage(context: Context): AppLanguage {
        val prefs = context.applicationContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        return AppLanguage.fromCode(prefs.getString(KEY_APP_LANGUAGE, AppLanguage.SYSTEM.code))
    }

    fun saveLanguage(context: Context, language: AppLanguage) {
        val prefs = context.applicationContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        prefs.edit().putString(KEY_APP_LANGUAGE, language.code).apply()
    }

    /**
     * Build a Configuration-wrapped Context matching the selected in-app language
     * (or system default when [AppLanguage.SYSTEM]).
     */
    fun localizedContext(base: Context, language: AppLanguage = loadSavedLanguage(base)): Context {
        val locale = language.toLocale() ?: return base
        val config = Configuration(base.resources.configuration)
        config.setLocales(LocaleList(locale))
        return base.createConfigurationContext(config)
    }

    fun getString(context: Context?, @StringRes resId: Int, vararg args: Any): String {
        if (context == null) return ""
        val ctx = localizedContext(context)
        return if (args.isEmpty()) ctx.getString(resId) else ctx.getString(resId, *args)
    }
}
