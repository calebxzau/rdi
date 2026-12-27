package calebxzau.rdi.mc.client.dm

import java.net.URI

/** The launcher selects the network policy once, before the first DM session. */
internal enum class DmNetwork {
    Kotlin, Local, Service;

    fun validate(config: DmConfig, issuer: URI) {
        validateTransport(config)
        validateIssuer(issuer)
    }

    fun validateTransport(config: DmConfig) {
        if (this == Local) {
            require(config.master == null && config.gateway == null && config.baseUri.rawPath == "/") {
                "启动器写入试验要求本机直连"
            }
            DmPrefetchMode.requireLocal(config.baseUri)
            return
        }
        validateHttp(config.baseUri, rootOnly = this == Service)
        config.master?.let { validateHttp(it, rootOnly = true) }
    }

    fun validateIssuer(issuer: URI) {
        if (this == Local) DmPrefetchMode.requireLocal(issuer)
        else validateHttp(issuer, rootOnly = false)
    }

    private fun validateHttp(uri: URI, rootOnly: Boolean) {
        if (this == Kotlin && uri.scheme == "http") {
            DmPrefetchMode.requireLocal(uri)
            return
        }
        require(uri.scheme == "https" && !uri.host.isNullOrBlank() &&
            uri.rawUserInfo == null && uri.rawQuery == null && uri.rawFragment == null &&
            (uri.port == -1 || uri.port in 1..65535) &&
            (!rootOnly || uri.rawPath.isEmpty() || uri.rawPath == "/")) { "DM服务地址无效" }
    }

    fun endpoint(info: DmGatewayInfo, config: DmConfig): DmEndpoint {
        if (this == Service) require(info.worldCheckpointApiVersion == 3) { "房间存档同步版本不匹配" }
        val publicHost = info.publicHost ?: config.baseUri.host
        val host = if (publicHost.contains(':') && !publicHost.startsWith("[")) "[$publicHost]" else publicHost
        val direct = DmEndpoint.parse("$host:${info.tunnelPort}").getOrThrow()
        if (this == Local) require(direct.host == "127.0.0.1" || direct.host == "::1") {
            "本机测试仅允许连接本机房间"
        }
        return direct
    }

    companion object {
        fun select(
            mode: String?, writer: Boolean, tunnel: Boolean, prefetch: Boolean, requiresLauncher: Boolean = false,
        ): DmNetwork {
            require(!requiresLauncher || (writer && tunnel)) { "此游戏版本要求启用RDI启动器的存档同步和联机隧道" }
            require(!writer || !prefetch) { "启动器写入与访客预下载试验不能同时启用" }
            if (mode == null) return if (writer || prefetch) Local else Kotlin
            require(mode == "service" && writer && tunnel) { "启动器DM网络配置无效" }
            return Service
        }
    }
}
