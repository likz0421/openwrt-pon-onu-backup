// SPDX-License-Identifier: GPL-2.0-only

'use strict';
'require dom';
'require fs';
'require ui';
'require view';

/*
 * LuCI frontend for pon-onu-backup.
 *
 * Layout, top to bottom, mirroring the real workflow:
 *   1. Live PON status (refreshable)    - see what the link is doing
 *   2. One-click internet setup         - configure SN/LOID/VLAN/PPPoE
 *   3. Link control & diagnostics       - restart link, download debug bundle
 *   4. Backup / restore                 - save and roll back the whole setup
 *   5. Online self-update               - keep the tool current
 *
 * The Rust CLI prints one JSON object per command, so every action goes
 * through fs.exec(CLI, args) and is parsed uniformly. Destructive actions
 * always confirm first; failures are surfaced as notifications and never
 * leave a button stuck in a busy state.
 */

var CLI = '/usr/sbin/pon-onu-backup';
var BACKUP_DIR = '/tmp/pon-onu-backup';
var UPLOAD_PATH = BACKUP_DIR + '/upload.tar.gz';
var DEBUG_BUNDLE = '/tmp/pon-debug.tar.gz';
var STYLESHEET = 'view/pon-onu-backup/style.css';

/* ---------------------------------------------------------------- helpers */

function run(args) {
	return fs.exec(CLI, args).then(function(res) {
		var reply;

		if (res.stderr && res.stderr.trim())
			console.warn('pon-onu-backup:', res.stderr.trim());

		try {
			reply = JSON.parse(res.stdout || '{}');
		} catch (e) {
			throw new Error(_('The backup tool returned an unreadable response.'));
		}

		if (res.code !== 0 || reply.ok === false)
			throw new Error(reply.error || _('Operation failed.'));

		return reply;
	});
}

/* An optional probe must never block the rest of the page from rendering. */
function optional(args, fallback) {
	return run(args).catch(function() { return fallback; });
}

function ensureStylesheet() {
	var href;

	if (document.querySelector('link[data-pon-backup-stylesheet]'))
		return;

	href = (typeof L.resource == 'function') ? L.resource(STYLESHEET) : null;

	if (!href)
		href = ((L.env && L.env.base_url) || '/luci-static/resources') + '/' + STYLESHEET;

	document.head.appendChild(E('link', {
		'rel': 'stylesheet',
		'href': href,
		'data-pon-backup-stylesheet': ''
	}));
}

function formatSize(bytes) {
	var units = [ 'B', 'KiB', 'MiB', 'GiB' ];
	var size = Number(bytes) || 0;
	var unit = 0;

	while (size >= 1024 && unit < units.length - 1) {
		size /= 1024;
		unit++;
	}

	return '%s %s'.format(size >= 10 || unit === 0 ? size.toFixed(0) : size.toFixed(1), units[unit]);
}

function formatDate(epoch) {
	if (!epoch)
		return _('unknown');

	try {
		return new Date(epoch * 1000).toLocaleString();
	} catch (e) {
		return String(epoch);
	}
}

function notify(message, type) {
	// 用限时通知：几秒后自动淡出关闭，不再需要手动点 Dismiss。
	// 用 addNotification 的通知会一直挂在页面顶部，用户以为弹窗卡住了。
	var node;
	if (typeof ui.addTimeLimitedNotification === 'function')
		node = ui.addTimeLimitedNotification(null, E('p', {}, message), 5000, type || 'info');
	else
		node = ui.addNotification(null, E('p', {}, message), type || 'info');
	return node;
}

function busy(button, state) {
	if (!button)
		return;
	button.disabled = !!state;
	button.classList[state ? 'add' : 'remove']('spinning');
}

function labelForTarget(name) {
	switch (name) {
	case 'pon': return _('PON plugins (pbs05)');
	case 'onu': return _('ONU plugins (naoki66)');
	case 'all': return _('PON + ONU');
	default: return name || _('unknown');
	}
}

function downloadBlob(path, filename) {
	return fs.read_direct(path, 'blob').then(function(blob) {
		var url = window.URL.createObjectURL(blob);
		var link = document.createElement('a');

		link.style.display = 'none';
		link.href = url;
		link.download = filename;
		document.body.appendChild(link);
		link.click();
		link.remove();
		window.URL.revokeObjectURL(url);
	});
}

function isOn(value) {
	return value === true || value === 'true' || value === 1 || value === '1' || value === 'up' || value === 'ok';
}

/*
 * pondctl authentication_meaning values (from airoha-pon-daemons, CTC LOID
 * Authentication ME). Map each to a translated label and a severity so the
 * row reads in Chinese and is not falsely shown as a warning in the neutral
 * "not reported" / SN-auth case.
 */
function authInfo(value) {
	// CTC LOID auth也是数值码（0..4），上游 QM 里两种形态都可能出现
	if (value === 0 || value === '0') value = 'not-authenticated';
	else if (value === 1 || value === '1') value = 'accepted';
	else if (value === 2 || value === '2') value = 'loid-not-found';
	else if (value === 3 || value === '3') value = 'password-mismatch';
	else if (value === 4 || value === '4') value = 'loid-conflict';
	switch (value) {
	case 'accepted':            return { text: _('Accepted'), severity: 'ok' };
	case 'not-authenticated':   return { text: _('Not authenticated'), severity: 'error' };
	case 'loid-not-found':      return { text: _('LOID does not exist'), severity: 'error' };
	case 'password-mismatch':   return { text: _('LOID exists but password is incorrect'), severity: 'error' };
	case 'loid-conflict':       return { text: _('LOID is already used by another ONU'), severity: 'error' };
	case 'reserved-status':     return { text: _('Reserved authentication status'), severity: 'warn' };
	case 'not-reported':        return { text: _('Not reported'), severity: null };
	case 'not-requested':       return { text: _('OLT did not request authentication'), severity: null };
	case 'pending':             return { text: _('Pending'), severity: null };
	default:                    return { text: value || _('unknown'), severity: null };
	}
}

/* ------------------------------------------------------- status rendering */

function modeText(mode) {
	switch (mode) {
	case 'gpon': return 'GPON';
	case 'xgpon': return 'XG-PON';
	case 'xgspon': return 'XGS-PON';
	case 'epon-1g': return 'EPON 1G/1G';
	case 'epon-10g-1g': return '10G-EPON 10G/1G';
	case 'epon-10g-10g': return '10G-EPON 10G/10G';
	case 'none': return _('not active');
	default: return mode || '-';
	}
}

function fixed(value, unit, digits) {
	if (value === undefined || value === null || value === '')
		return null;
	var num = Number(value);
	if (isNaN(num))
		return String(value) + (unit || '');
	return num.toFixed(digits == null ? 2 : digits) + (unit || '');
}

/*
 * `ponctl status --json` returns a grouped snapshot:
 *   { schema_version, line:{}, frontend:{}, registration:{}, datapath:{}, counters:{} }
 * while `pondctl status --line X` returns a flat object. Read from the real
 * groups, not from the top level, or every row ends up empty.
 */
function statusRows(detail, status) {
	var rows = [];
	var ponctl = (detail && detail.ponctl) || {};
	var pondctl = (detail && detail.pondctl) || {};
	var line = ponctl.line || {};
	var frontend = ponctl.frontend || {};
	var datapath = ponctl.datapath || {};
	var NOT = _('not detected');

	function row(label, value, severity) {
		var text = value;
		if (text === undefined || text === null || text === '')
			text = NOT;
		return E('tr', {}, [
			E('td', { 'class': 'left' }, label),
			E('td', { 'class': severity ? ('pon-sev-' + severity) : '' }, String(text))
		]);
	}

	rows.push(row(_('Tool version'), status.version || '-'));
	rows.push(row(_('PON device'), detail ? detail.device : '-'));
	rows.push(row(_('Line'), detail ? detail.line : '-'));

	if (ponctl.error) {
		rows.push(row(_('Link status'), ponctl.error, 'error'));
	}
	else if (!ponctl.line) {
		rows.push(row(_('Link status'), _('Invalid status response'), 'warn'));
	}
	else {
		var active = line.active_mode;
		if (active === 'none')
			active = '';
		var configured = line.configured_mode || '';
		var up = !!active;
		rows.push(row(_('Link status'), up ? _('up') : _('down'), up ? 'ok' : 'warn'));
		rows.push(row(_('Line mode'), modeText(active || configured)));
		if (line.mode_pending === true)
			rows.push(row(_('Mode change pending'), _('yes'), 'warn'));
		rows.push(row(_('Optical signal'), isOn(line.optical_signal) ? _('yes') : _('no'),
			isOn(line.optical_signal) ? 'ok' : 'error'));
	}

	if (frontend.error)
		rows.push(row(_('Optical module'), frontend.error, 'warn'));
	else
		rows.push(row(_('Optical module'), frontend.vendor || frontend.name || _('detected')));
	rows.push(row(_('RX power'), fixed(frontend.rx_power_dbm, ' dBm', 2)));
	rows.push(row(_('TX power'), fixed(frontend.tx_power_dbm, ' dBm', 2)));
	rows.push(row(_('Temperature'), fixed(frontend.temperature_celsius, ' °C', 1)));

	rows.push(row(_('Data path'), isOn(datapath.data_path_configured) ? _('up') : _('down'),
		isOn(datapath.data_path_configured) ? 'ok' : 'error'));

	if (pondctl.error) {
		rows.push(row(_('Authentication'), pondctl.error, 'warn'));
		rows.push(row(_('LOID configured'), NOT, 'warn'));
	}
	else {
		var auth = pondctl.authentication_meaning || pondctl.authentication_status;
		var authShown = authInfo(auth);
		rows.push(row(_('Authentication'), authShown.text, authShown.severity));
		rows.push(row(_('LOID configured'), isOn(pondctl.loid_configured) ? _('yes') : _('no'),
			isOn(pondctl.loid_configured) ? 'ok' : 'warn'));
	}

	var idTargets = (status.identity_targets || []).map(function(t) { return t.id; });
	rows.push(row(_('Board identity targets'), idTargets.length ? idTargets.join(', ') : _('none declared')));

	return E('table', { 'class': 'table pon-status-table' }, rows);
}

/* ------------------------------------------------------------------ view */

return view.extend({
	load: function() {
		// 只保留毫秒级且不依赖 PON 链路的本地命令。
		// 关键教训：绝不在 load() 里放任何可能慢/卡的命令——
		//  * update check 会联网，慢网会触发 XHR 超时；
		//  * link status 调用 ponctl/pondctl，PON 未就绪时驱动会阻塞几十秒。
		// 这类命令一律改成页面渲染后异步填充（见 render 末尾的异步 link status），
		// 否则整页一直停在"正在加载视图"，直到最慢的那个请求返回。
		return Promise.all([
			run([ 'status' ]),
			run([ 'list' ]),
			optional([ 'config', 'show' ], {})
		]).then(function(results) {
			return {
				status: results[0],
				detail: null,
				list: results[1],
				prov: results[2] || {},
				update: null
			};
		});
	},

	render: function(state) {
		var self = this;
		var status = state.status || {};
		var backups = (state.list && state.list.backups) || [];
		var update = state.update;

		ensureStylesheet();
		this.state = state;

		return E('div', { 'class': 'pon-backup' }, [
			E('h2', {}, _('PON / ONU one-click manager')),
			E('p', { 'class': 'cbi-section-descr' },
				_('Configure internet access, watch the live link, back up and restore the whole setup, and update the tool online.')),

			/* 1. Live status */
			E('div', { 'class': 'cbi-section' }, [
				E('h3', {}, _('Live PON status')),
				E('div', { 'id': 'pon-live-status' }, statusRows(state.detail, status)),
				E('div', { 'class': 'cbi-page-actions' },
					E('button', {
						'class': 'cbi-button',
						'id': 'pon-status-refresh',
						'click': ui.createHandlerFn(self, 'handleRefreshStatus')
					}, [ _('Refresh status') ]))
			]),

			/* 2. One-click setup */
			E('div', { 'class': 'cbi-section' }, [
				E('h3', {}, _('One-click internet setup')),
				E('p', { 'class': 'cbi-section-descr' },
					_('Fill in the values your ISP gave you. The tool writes the PON identity (SN, LOID, device ID, versions), creates a VLAN 802.1Q device on the PON uplink, sets the PPPoE WAN, then restarts the PON link. Current values are prefilled when detected. Original files are saved under /tmp before any change.')),
				this.renderProvisionForm(state.prov || {})
			]),

			/* 3. Link control & diagnostics */
			E('div', { 'class': 'cbi-section' }, [
				E('h3', {}, _('Link control & diagnostics')),
				E('p', { 'class': 'cbi-section-descr' },
					_('Restart the PON link when the operator requires it, or download a diagnostic bundle for support.')),
				E('div', { 'class': 'cbi-page-actions' }, [
					E('button', {
						'class': 'cbi-button cbi-button-action',
						'id': 'pon-link-restart',
						'click': ui.createHandlerFn(self, 'handleRestartLink')
					}, [ _('Restart PON link') ]),
					E('button', {
						'class': 'cbi-button',
						'id': 'pon-diagnose',
						'click': ui.createHandlerFn(self, 'handleDiagnose')
					}, [ _('Collect diagnostics') ])
				])
			]),

			/* 4. Backup / restore */
			E('div', { 'class': 'cbi-section' }, [
				E('h3', {}, _('Backup & restore')),
				E('div', { 'class': 'pon-backup-row' }, [
					E('label', {}, _('Plugin family')),
					E('select', { 'id': 'pon-backup-target', 'class': 'cbi-input-select' }, [
						E('option', { 'value': 'all' }, _('PON + ONU')),
						E('option', { 'value': 'pon' }, _('PON plugins only')),
						E('option', { 'value': 'onu' }, _('ONU plugins only'))
					])
				]),
				E('div', { 'class': 'pon-backup-row' }, [
					E('label', {}, _('Name (optional)')),
					E('input', {
						'type': 'text', 'id': 'pon-backup-name', 'class': 'cbi-input-text',
						'placeholder': _('auto-generated')
					})
				]),
				E('div', { 'class': 'cbi-page-actions' },
					E('button', {
						'class': 'cbi-button cbi-button-action', 'id': 'pon-backup-create',
						'click': ui.createHandlerFn(self, 'handleCreate')
					}, [ _('Create backup') ])),
				E('div', { 'class': 'pon-backup-row' }, [
					E('label', { 'for': 'pon-board-identity' }, _('Board identity')),
					E('input', {
						'type': 'checkbox', 'id': 'pon-board-identity', 'checked': true
					}),
					E('span', { 'class': 'cbi-section-descr' },
						_('Include identity images when backing up and writing them back when restoring. Uncheck on a different device, or if the identity helper is unavailable.'))
				]),
				E('div', { 'id': 'pon-backup-list' }, this.renderBackupList(backups)),
				E('div', { 'class': 'cbi-page-actions' }, [
					E('button', {
						'class': 'cbi-button', 'id': 'pon-backup-upload',
						'click': ui.createHandlerFn(self, 'handleUpload')
					}, [ _('Upload backup file') ]),
					E('button', {
						'class': 'cbi-button cbi-button-negative', 'id': 'pon-backup-restore-uploaded',
						'click': ui.createHandlerFn(self, 'handleRestoreUploaded')
					}, [ _('Restore uploaded file') ])
				])
			]),

			/* 5. Online update */
			E('div', { 'class': 'cbi-section' }, [
				E('h3', {}, _('Online update')),
				E('div', { 'id': 'pon-update-info' }, self.renderUpdateInfo(update, status)),
				E('p', { 'class': 'cbi-section-descr' },
					_('Domestic access: the updater tries fast mirrors first, then falls back to the direct GitHub connection. Set "mirror" in /etc/config/pon-onu-backup to use your own, or to "direct" to disable them.')),
				E('div', { 'class': 'cbi-page-actions' }, [
					E('button', {
						'class': 'cbi-button', 'id': 'pon-backup-check-update',
						'click': ui.createHandlerFn(self, 'handleCheckUpdate')
					}, [ _('Check for updates') ]),
					E('button', {
						'class': 'cbi-button cbi-button-action', 'id': 'pon-backup-install-update',
						'click': ui.createHandlerFn(self, 'handleInstallUpdate')
					}, [ _('Install update') ])
				])
			])
		]);

		// 页面已经渲染完成，再异步拉取 link status。PON 未就绪时 ponctl
		// 可能阻塞，这样不会拖住整页"正在加载视图"；状态表格稍后自行刷新。
		// setTimeout(0) 确保 DOM 已被 LuCI 挂载后再取元素。
		setTimeout(function() {
			var container = document.getElementById('pon-live-status');
			if (!container)
				return;
			dom.content(container, E('p', { 'class': 'cbi-section-descr' }, _('Reading live link status...')));
			optional([ 'link', 'status' ], { detail: null }).then(function(reply) {
				var detail = reply && reply.detail;
				dom.content(container, statusRows(detail, state.status || {}));
			});
		}, 0);
	},

	/* ------------------------------ provisioning form ------------------- */
	renderProvisionForm: function(current) {
		var cur = current || {};
		function field(label, id, type, value, placeholder, hint) {
			return E('div', { 'class': 'pon-backup-row' }, [
				E('label', { 'for': id }, label),
				E('input', {
					'type': type || 'text', 'id': id, 'class': 'cbi-input-text',
					'value': value || '', 'placeholder': placeholder || ''
				}),
				hint ? E('span', { 'class': 'cbi-section-descr pon-field-hint' }, hint) : null
			]);
		}

		var rows = [
			field(_('Serial number (SN)'), 'prov-sn', 'text', cur.serial_number, 'ABCD12345678 or VEND12345678',
				_('The PON serial number registered with your ISP. Usually 12 characters.')),
			field(_('LOID'), 'prov-loid', 'text', cur.loid, '',
				_('Logical ONU ID given by the ISP for authentication.')),
			field(_('LOID password (optional)'), 'prov-loid-pass', 'password', cur.loid_password, '', ''),
			field(_('Device ID (equipment ID)'), 'prov-equip', 'text', cur.equipment_id, '',
				_('Equipment identifier reported to the OLT. Leave empty if unsure.')),
			field(_('Device model (optional)'), 'prov-model', 'text', cur.model, '', ''),
			field(_('Hardware version'), 'prov-hw', 'text', cur.hardware_version, 'V1.0', ''),
			field(_('Software version'), 'prov-sw', 'text', cur.software_version, 'V2.0', ''),
			E('div', { 'class': 'pon-backup-row' }, [
				E('label', { 'for': 'prov-mode' }, _('PON mode')),
				E('select', { 'id': 'prov-mode', 'class': 'cbi-input-select' }, [
					E('option', { 'value': '' }, _('Keep current')),
					E('option', { 'value': 'xgpon' }, 'XG-PON'),
					E('option', { 'value': 'xgspon' }, 'XGS-PON'),
					E('option', { 'value': 'epon-10g-1g' }, '10G-EPON 10G/1G'),
					E('option', { 'value': 'epon-10g-10g' }, '10G-EPON 10G/10G')
				])
			]),
			field(_('PON uplink device'), 'prov-uplink', 'text', cur.uplink || 'pon0', 'pon0',
				_('The PON network interface name, usually pon0.')),
			field(_('Internet VLAN ID (1-4094)'), 'prov-vlan', 'number', cur.vlan_id || '', '100',
				_('VLAN ID supplied by your ISP for internet access.')),
			field(_('PPPoE username'), 'prov-user', 'text', cur.pppoe_username, '', ''),
			field(_('PPPoE password'), 'prov-pass', 'password', cur.pppoe_password, '', ''),
			field(_('PPPoE MTU'), 'prov-mtu', 'number', cur.mtu || 1492, '1492', ''),
			E('div', { 'class': 'cbi-page-actions' },
				E('button', {
					'class': 'cbi-button cbi-button-action', 'id': 'provision-apply',
					'click': ui.createHandlerFn(this, 'handleProvision')
				}, [ _('Apply configuration and restart PON') ]))
		];

		return E('div', { 'class': 'pon-backup-provision' }, rows);
	},

	/* ------------------------------ backup list ------------------------- */
	renderBackupList: function(backups) {
		var self = this;

		if (!backups.length)
			return E('p', { 'class': 'cbi-section-descr' }, _('No backups found.'));

		return E('table', { 'class': 'table' }, [
			E('thead', {}, E('tr', {}, [
				E('th', {}, _('File')), E('th', {}, _('Family')), E('th', {}, _('Created')),
				E('th', {}, _('Size')), E('th', {}, _('Actions'))
			])),
			E('tbody', {}, backups.map(function(backup) {
				var info = backup.info || {};
				var name = backup.name;

				return E('tr', {}, [
					E('td', {}, name),
					E('td', {}, labelForTarget(info.target)),
					E('td', {}, formatDate(info.created_at)),
					E('td', {}, formatSize(backup.size)),
					E('td', {}, [
						E('button', { 'class': 'cbi-button cbi-button-small', 'click': function() {
							downloadBlob(BACKUP_DIR + '/' + name, name).catch(function(e) {
								notify(_('Download failed: %s').format(e.message), 'danger');
							});
						} }, [ _('Download') ]),
						' ',
						E('button', { 'class': 'cbi-button cbi-button-small cbi-button-positive',
							'click': ui.createHandlerFn(self, 'handleRestore', name, info.target) }, [ _('Restore') ]),
						' ',
						E('button', { 'class': 'cbi-button cbi-button-small cbi-button-negative',
							'click': ui.createHandlerFn(self, 'handleDelete', name) }, [ _('Delete') ])
					])
				]);
			}))
		]);
	},

	/* Refresh only the status table, not the whole page. */
	handleRefreshStatus: function(ev) {
		var button = document.getElementById('pon-status-refresh');
		var container = document.getElementById('pon-live-status');

		busy(button, true);
		return Promise.all([ run([ 'status' ]), run([ 'link', 'status' ]) ]).then(function(results) {
			var status = results[0];
			var detail = results[1].detail;

			dom.content(container, statusRows(detail, status));
			notify(_('Status refreshed.'), 'info');
		}).catch(function(e) {
			notify(_('Refresh failed: %s').format(e.message), 'danger');
		}).finally(function() { busy(button, false); });
	},

	handleProvision: function(ev) {
		function val(id) {
			var el = document.getElementById(id);
			return el ? String(el.value).trim() : '';
		}

		var config = {
			serial_number: val('prov-sn'),
			loid: val('prov-loid'),
			loid_password: val('prov-loid-pass'),
			equipment_id: val('prov-equip'),
			model: val('prov-model'),
			hardware_version: val('prov-hw'),
			software_version: val('prov-sw'),
			mode: val('prov-mode'),
			uplink: val('prov-uplink') || 'pon0',
			vlan_id: parseInt(val('prov-vlan'), 10) || 0,
			pppoe_username: val('prov-user'),
			pppoe_password: val('prov-pass'),
			mtu: parseInt(val('prov-mtu'), 10) || 1492
		};

		if (!window.confirm(_('This writes the PON identity and PPPoE WAN configuration, then restarts the PON link. Continue?')))
			return Promise.resolve();

		var button = document.getElementById('provision-apply');
		busy(button, true);

		return run([ 'provision', '--config', JSON.stringify(config) ]).then(function(reply) {
			var report = reply.report || {};

			notify(_('Configuration applied. VLAN device %s, PON restarted: %s. Original config: %s')
				.format(report.vlan_device || '-', report.pon_restarted ? _('yes') : _('no'),
					report.rollback_dir || '/tmp'), 'info');
		}).catch(function(e) {
			notify(_('Configuration failed: %s').format(e.message), 'danger');
		}).finally(function() { busy(button, false); });
	},

	handleRestartLink: function(ev) {
		var button = document.getElementById('pon-link-restart');

		if (!window.confirm(_('Restart the PON link? The connection will drop briefly.')))
			return Promise.resolve();

		busy(button, true);
		return run([ 'link', 'restart' ]).then(function() {
			notify(_('PON link restarted. Status will settle in a few seconds.'), 'info');
		}).catch(function(e) {
			notify(_('Restart failed: %s').format(e.message), 'danger');
		}).finally(function() { busy(button, false); });
	},

	handleDiagnose: function(ev) {
		var button = document.getElementById('pon-diagnose');

		busy(button, true);
		return run([ 'diagnose' ]).then(function(reply) {
			var file = reply.file || DEBUG_BUNDLE;
			return downloadBlob(file, 'pon-debug.tar.gz').then(function() {
				notify(_('Diagnostic bundle downloaded.'), 'info');
			});
		}).catch(function(e) {
			notify(_('Diagnostics failed: %s').format(e.message), 'danger');
		}).finally(function() { busy(button, false); });
	},

	handleCreate: function(ev) {
		var self = this;
		var button = document.getElementById('pon-backup-create');
		var target = document.getElementById('pon-backup-target').value;
		var nameEl = document.getElementById('pon-backup-name');
		var name = nameEl ? nameEl.value.trim() : '';
		var identityEl = document.getElementById('pon-board-identity');
		var withIdentity = identityEl ? identityEl.checked : true;
		var args = [ 'backup', '--target', target ];

		if (name)
			args.push('--name', name);
		if (!withIdentity)
			args.push('--skip-identity');

		busy(button, true);
		return run(args).then(function(reply) {
			notify(_('Backup created: %s (%s)').format(reply.file, formatSize(reply.size)), 'info');
			return run([ 'list' ]);
		}).then(function(list) {
			dom.content(document.getElementById('pon-backup-list'), self.renderBackupList(list.backups || []));
		}).catch(function(e) {
			notify(_('Backup failed: %s').format(e.message), 'danger');
		}).finally(function() { busy(button, false); });
	},

	handleRestore: function(name, family) {
		var args = [ 'restore', name, '--target', family || 'all' ];
		var identityEl = document.getElementById('pon-board-identity');
		var withIdentity = identityEl ? identityEl.checked : true;

		if (!withIdentity)
			args.push('--skip-identity');

		if (!window.confirm(_('Restoring replaces the current UCI configuration%s. Continue?')
			.format(withIdentity ? _(' and board identity images') : '')))
			return Promise.resolve();

		return run(args).then(function(reply) {
			var report = reply.report || {};

			notify(_('Restore finished. UCI: %s. Identity: %s. Please reboot the device.')
				.format((report.restored_uci || []).join(', ') || '-',
					(report.restored_identity || []).join(', ') || '-'), 'info');
		}).catch(function(e) {
			notify(_('Restore failed: %s').format(e.message), 'danger');
		});
	},

	handleUpload: function() {
		return ui.uploadFile(UPLOAD_PATH).then(function() {
			notify(_('File uploaded to %s. Click "Restore uploaded file" to apply it.').format(UPLOAD_PATH), 'info');
		}).catch(function(e) {
			notify(_('Upload failed: %s').format(e.message), 'danger');
		});
	},

	handleRestoreUploaded: function() {
		var identityEl = document.getElementById('pon-board-identity');
		var withIdentity = identityEl ? identityEl.checked : true;
		var args = [ 'restore', UPLOAD_PATH, '--target', 'all' ];

		if (!withIdentity)
			args.push('--skip-identity');

		if (!window.confirm(_('Restore the uploaded backup? This replaces the current configuration%s.')
			.format(withIdentity ? _(' and board identity images') : '')))
			return Promise.resolve();

		return run(args).then(function(reply) {
			var report = reply.report || {};

			notify(_('Restore finished. UCI: %s. Identity: %s. Please reboot the device.')
				.format((report.restored_uci || []).join(', ') || '-',
					(report.restored_identity || []).join(', ') || '-'), 'info');
		}).catch(function(e) {
			notify(_('Restore failed: %s').format(e.message), 'danger');
		});
	},

	handleDelete: function(name) {
		if (!window.confirm(_('Delete backup %s? This cannot be undone.').format(name)))
			return Promise.resolve();

		return run([ 'delete', name ]).then(function() {
			notify(_('Backup %s deleted.').format(name), 'info');
			window.location.reload();
		}).catch(function(e) {
			notify(_('Delete failed: %s').format(e.message), 'danger');
		});
	},

	/* Update panel; rendered empty at load, filled on demand by "Check for updates".
	 * Keeping the network call out of load() avoids the LuCI XHR timeout. */
	renderUpdateInfo: function(update, status) {
		var cur = (update && update.current) || (status && status.version) || '-';
		var nodes = [
			E('p', {}, '%s: %s / %s'.format(_('Version'), cur,
				(update && update.latest) || '-'))
		];

		if (!update) {
			nodes.push(E('p', { 'class': 'cbi-section-descr' },
				_('Version check is not run automatically. Click "Check for updates" to query GitHub Releases.')));
		}
		else if (update.notes) {
			nodes.push(E('pre', { 'class': 'pon-backup-notes' }, update.notes));
		}
		else {
			nodes.push(E('p', { 'class': 'cbi-section-descr' }, _('No release notes published.')));
		}

		if (update && update.available)
			nodes.push(E('p', { 'class': 'pon-sev-ok' },
				_('Update available: %s -> %s.').format(update.current, update.latest)));

		return nodes;
	},

	handleCheckUpdate: function() {
		var self = this;
		var button = document.getElementById('pon-backup-check-update');
		var container = document.getElementById('pon-update-info');

		busy(button, true);
		// 联网检查可能较慢：这里明确告知用户正在检查，且用 run() 的单次请求，
		// 结果回填到面板而不是依赖整页 load。
		return run([ 'update', 'check' ]).then(function(reply) {
			var info = reply.update || {};
			if (container)
				dom.content(container, self.renderUpdateInfo(info, self.state && self.state.status));
			if (info.available)
				notify(_('Update available: %s -> %s.').format(info.current, info.latest), 'info');
			else
				notify(_('Already up to date (%s).').format(info.current), 'info');
		}).catch(function(e) {
			notify(_('Update check failed: %s').format(e.message), 'danger');
		}).finally(function() { busy(button, false); });
	},

	handleInstallUpdate: function() {
		var self = this;
		var button = document.getElementById('pon-backup-install-update');

		if (!window.confirm(_('Download and install the latest version? The LuCI page will need to be reloaded afterwards.')))
			return Promise.resolve();

		busy(button, true);
		return run([ 'update', 'install' ]).then(function(reply) {
			notify(_('Update installed: %s').format(reply.message), 'info');
			window.setTimeout(function() { window.location.reload(); }, 2500);
		}).catch(function(e) {
			notify(_('Update failed: %s').format(e.message), 'danger');
		}).finally(function() { busy(button, false); });
	}
});
