// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端「主进程」打包入口（scripts/build.mjs 打成 www/js/core.js，挂到 window.PPCore）。
// auth.js / signaling.js 直接引用桌面端源码（src/main/），不复制：手机端与桌面端的认证、信令协议是同一份代码。
'use strict';

const auth = require('../../../src/main/auth.js');
const { Signaling } = require('../../../src/main/signaling.js');
const { Controller } = require('./controller.js');
const { createStore, validServerUrl, DEFAULT_SERVER, DEV_BUILD } = require('./store.js');
const { randomUUID } = require('../shims/crypto.js');

module.exports = { auth, Signaling, Controller, createStore, validServerUrl, DEFAULT_SERVER, DEV_BUILD, uuid: randomUUID };
