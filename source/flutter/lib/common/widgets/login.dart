import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common/hbbs/hbbs.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/models/user_model.dart';
import 'package:get/get.dart';
import 'package:flutter_svg/flutter_svg.dart';
import 'package:url_launcher/url_launcher.dart';

import '../../common.dart';
import '../../consts.dart';
import './dialog.dart';
import './oidc_auth_status.dart';

const kOpSvgList = [
  'github',
  'gitlab',
  'google',
  'apple',
  'okta',
  'facebook',
  'azure',
  'auth0',
  'microsoft'
];
const _requestingAccountAuth = 'Requesting account auth';
const _waitingAccountAuth = 'Waiting account auth';

class _OidcProviderBranding {
  final String label;
  final String iconKey;

  const _OidcProviderBranding({
    required this.label,
    required this.iconKey,
  });
}

_OidcProviderBranding _oidcProviderBranding(String op) {
  switch (op.toLowerCase()) {
    case 'azure':
      return _OidcProviderBranding(
        label: 'Microsoft',
        iconKey: 'microsoft',
      );
    default:
      return _OidcProviderBranding(
        label: {
              'github': 'GitHub',
              'gitlab': 'GitLab',
            }[op.toLowerCase()] ??
            toCapitalized(op),
        iconKey: op.toLowerCase(),
      );
  }
}

class _IconOP extends StatelessWidget {
  final String op;
  final String? icon;
  final EdgeInsets margin;
  const _IconOP(
      {Key? key,
      required this.op,
      required this.icon,
      this.margin = const EdgeInsets.symmetric(horizontal: 4.0)})
      : super(key: key);

  @override
  Widget build(BuildContext context) {
    final svgFile =
        kOpSvgList.contains(op.toLowerCase()) ? op.toLowerCase() : 'default';
    return Container(
      margin: margin,
      child: icon == null
          ? SvgPicture.asset(
              'assets/auth-$svgFile.svg',
              width: 20,
            )
          : SvgPicture.string(
              icon!,
              width: 20,
            ),
    );
  }
}

class ButtonOP extends StatelessWidget {
  final String op;
  final RxString curOP;
  final String? icon;
  final Color primaryColor;
  final double height;
  final Function() onTap;
  final bool Function() canStartAuth;

  const ButtonOP({
    Key? key,
    required this.op,
    required this.curOP,
    required this.icon,
    required this.primaryColor,
    required this.height,
    required this.onTap,
    required this.canStartAuth,
  }) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final branding = _oidcProviderBranding(op);
    final buttonLabel = translate("Continue with {${branding.label}}");
    return SizedBox(
      height: MyTheme.usesAndroidControls(context)
          ? kMinInteractiveDimension
          : height,
      width: 200,
      child: Obx(() => ElevatedButton(
          style: ElevatedButton.styleFrom(
            backgroundColor: primaryColor,
          ).copyWith(elevation: ButtonStyleButton.allOrNull(0.0)),
          onPressed:
              curOP.value == 'rustdesk' || !canStartAuth() ? null : onTap,
          child: Row(
            children: [
              SizedBox(
                width: 30,
                child: _IconOP(
                  op: branding.iconKey,
                  icon: icon,
                  margin: EdgeInsets.only(right: 5),
                ),
              ),
              Expanded(
                child: FittedBox(
                  fit: BoxFit.scaleDown,
                  child: Center(child: Text(buttonLabel)),
                ),
              ),
            ],
          ))),
    );
  }
}

class ConfigOP {
  final String op;
  final String? icon;
  ConfigOP({required this.op, required this.icon});
}

class _OidcAuthController {
  final RxString curOP = ''.obs;
  Future<void> _pendingOperation = Future<void>.value();
  int _authAttempt = 0;
  bool _closed = false;
  final _cancelInProgress = false.obs;

  bool _isCurrent(int authAttempt, String op) {
    return !_closed && authAttempt == _authAttempt && curOP.value == op;
  }

  Future<bool> start(String op) {
    if (!canStart()) {
      return Future<bool>.value(false);
    }
    final authAttempt = ++_authAttempt;
    curOP.value = op;
    // Web auth must start during the original user gesture so popups are allowed.
    if (isWeb) {
      return _startWeb(authAttempt, op);
    }
    final completer = Completer<bool>();
    _pendingOperation = _pendingOperation.then((_) async {
      if (!_isCurrent(authAttempt, op)) {
        completer.complete(false);
        return;
      }
      try {
        await bind.mainAccountAuthCancel();
        if (!_isCurrent(authAttempt, op)) {
          completer.complete(false);
          return;
        }
        await bind.mainAccountAuth(op: op, rememberMe: true);
        completer.complete(_isCurrent(authAttempt, op));
      } catch (error, stackTrace) {
        completer.completeError(error, stackTrace);
      }
    });
    return completer.future;
  }

  Future<bool> _startWeb(int authAttempt, String op) async {
    await bind.mainAccountAuth(op: op, rememberMe: true);
    return _isCurrent(authAttempt, op);
  }

  bool canStart() {
    return !_closed && !_cancelInProgress.value;
  }

  Future<bool> cancelCurrent(String op) {
    if (!canStart() || curOP.value != op) {
      return Future<bool>.value(false);
    }
    final authAttempt = ++_authAttempt;
    final completer = Completer<bool>();
    _cancelInProgress.value = true;
    _pendingOperation = _pendingOperation.then((_) async {
      try {
        await bind.mainAccountAuthCancel();
        completer.complete(_isCurrent(authAttempt, op));
      } catch (error, stackTrace) {
        completer.completeError(error, stackTrace);
      } finally {
        _cancelInProgress.value = false;
      }
    });
    return completer.future;
  }

  Future<void> _cancelBackend() async {
    try {
      await bind.mainAccountAuthCancel();
    } catch (error, stackTrace) {
      debugPrint('Failed to cancel account authentication $error');
      debugPrintStack(stackTrace: stackTrace);
    }
  }

  Future<void> close() async {
    if (_closed) {
      return;
    }
    final hasActiveOidcAuth =
        curOP.value.isNotEmpty && curOP.value != 'rustdesk';
    _closed = true;
    _authAttempt++;
    curOP.value = '';
    if (hasActiveOidcAuth) {
      await _cancelBackend();
    }
    await _pendingOperation;
    if (hasActiveOidcAuth) {
      await _cancelBackend();
    }
  }
}

class WidgetOP extends StatefulWidget {
  final ConfigOP config;
  final RxString curOP;
  final Function(Map<String, dynamic>) cbLogin;
  final Future<bool> Function(String) startAuth;
  final Future<bool> Function(String) cancelAuth;
  final bool Function() canStartAuth;
  const WidgetOP({
    Key? key,
    required this.config,
    required this.curOP,
    required this.cbLogin,
    required this.startAuth,
    required this.cancelAuth,
    required this.canStartAuth,
  }) : super(key: key);

  @override
  State<StatefulWidget> createState() {
    return _WidgetOPState();
  }
}

class _WidgetOPState extends State<WidgetOP> {
  Timer? _updateTimer;
  bool _isAuthStatusQueryInFlight = false;
  int _authAttempt = 0;
  String _stateMsg = '';
  String _failedMsg = '';
  String _url = '';

  @override
  void dispose() {
    super.dispose();
    _updateTimer?.cancel();
  }

  _beginQueryState(int authAttempt) {
    _updateTimer?.cancel();
    unawaited(_runAuthStatusQuery(() => _updateState(authAttempt)));
    _updateTimer = Timer.periodic(Duration(seconds: 1), (timer) {
      unawaited(_runAuthStatusQuery(() => _updateState(authAttempt)));
    });
  }

  Future<void> _runAuthStatusQuery(Future<void> Function() query) async {
    if (_isAuthStatusQueryInFlight) {
      return;
    }
    _isAuthStatusQueryInFlight = true;
    try {
      await query();
    } finally {
      _isAuthStatusQueryInFlight = false;
    }
  }

  Future<void> _launchAuthUrl(String url) async {
    try {
      final launched = await launchUrl(
        Uri.parse(url),
        mode: LaunchMode.externalApplication,
      );
      if (!launched) {
        debugPrint('Failed to open OIDC authentication URL');
      }
    } catch (error, stackTrace) {
      debugPrint(
          'Failed to open OIDC authentication URL (${error.runtimeType})');
      debugPrintStack(stackTrace: stackTrace);
    }
  }

  Future<void> _copyAuthUrl(String url) async {
    try {
      await Clipboard.setData(ClipboardData(text: url));
      showToast(
        translate('Copied'),
      );
    } catch (error, stackTrace) {
      debugPrint(
          'Failed to copy OIDC authentication URL (${error.runtimeType})');
      debugPrintStack(stackTrace: stackTrace);
      showToast(translate('Failed'));
    }
  }

  void _runCurrentAuthUrlAction(
    int authAttempt,
    String authUrl,
    Future<void> Function(String) action,
  ) {
    if (!mounted ||
        authAttempt != _authAttempt ||
        widget.curOP.value != widget.config.op ||
        authUrl.isEmpty ||
        _url != authUrl) {
      return;
    }
    unawaited(action(authUrl));
  }

  void _invalidateAuthAttempt() {
    _authAttempt++;
    _url = '';
  }

  bool _isCurrentAuthAttempt(int authAttempt) {
    return mounted &&
        authAttempt == _authAttempt &&
        widget.curOP.value == widget.config.op;
  }

  Future<void> _handleAuthFailure(
    int authAttempt,
    Object error,
    String operation,
  ) async {
    debugPrint('Failed to $operation $error');
    if (!_isCurrentAuthAttempt(authAttempt)) {
      return;
    }
    _updateTimer?.cancel();
    setState(() => _failedMsg = 'Failed');
    try {
      final canceled = await widget.cancelAuth(widget.config.op);
      if (!canceled || !_isCurrentAuthAttempt(authAttempt)) {
        return;
      }
    } catch (cancelError, stackTrace) {
      debugPrint('Failed to cancel account authentication $cancelError');
      debugPrintStack(stackTrace: stackTrace);
      return;
    }
    setState(() {
      _invalidateAuthAttempt();
      widget.curOP.value = '';
    });
  }

  Future<void> _updateState(int authAttempt) {
    if (!mounted ||
        authAttempt != _authAttempt ||
        widget.curOP.value != widget.config.op) {
      _updateTimer?.cancel();
      return Future<void>.value();
    }
    return bind.mainAccountAuthResult().then<void>((result) {
      if (!mounted ||
          authAttempt != _authAttempt ||
          widget.curOP.value != widget.config.op ||
          result.isEmpty) {
        return;
      }
      final resultMap = jsonDecode(result);
      if (resultMap == null) {
        return;
      }
      final String backendStateMsg = resultMap['state_msg'];
      String failedMsg = resultMap['failed_msg'];
      final String? url = resultMap['url'];
      final stateMsg = backendStateMsg == _requestingAccountAuth &&
              (url == null || url.isEmpty)
          ? _waitingAccountAuth
          : backendStateMsg;
      final bool urlLaunched = (resultMap['url_launched'] as bool?) ?? false;
      final authBody = resultMap['auth_body'];
      if (authBody != null) {
        _updateTimer?.cancel();
        _invalidateAuthAttempt();
        widget.curOP.value = '';
        widget.cbLogin(authBody is Map<String, dynamic>
            ? authBody : const <String, dynamic>{});
        return;
      }
      final stateChanged = _stateMsg != stateMsg || _failedMsg != failedMsg;
      final newUrl = _url.isEmpty && url != null && url.isNotEmpty ? url : null;
      if (!stateChanged && newUrl == null) {
        return;
      }
      setState(() {
        _stateMsg = stateMsg;
        _failedMsg = failedMsg;
        if (newUrl != null) {
          _url = newUrl;
        }
        if (failedMsg.isNotEmpty) {
          _invalidateAuthAttempt();
          widget.curOP.value = '';
          _updateTimer?.cancel();
        }
      });
      if (newUrl != null && failedMsg.isEmpty && !urlLaunched) {
        unawaited(_launchAuthUrl(newUrl));
      }
    }).catchError(
      (e) => _handleAuthFailure(
        authAttempt,
        e,
        'query account authentication',
      ),
    );
  }

  int _resetState() {
    _updateTimer?.cancel();
    setState(() {
      _invalidateAuthAttempt();
      _stateMsg = _waitingAccountAuth;
      _failedMsg = '';
    });
    return _authAttempt;
  }

  @override
  Widget build(BuildContext context) {
    return Column(
      children: [
        ButtonOP(
          op: widget.config.op,
          curOP: widget.curOP,
          icon: widget.config.icon,
          primaryColor: str2color(widget.config.op, 0x7f),
          height: 36,
          canStartAuth: widget.canStartAuth,
          onTap: () async {
            if (!widget.canStartAuth()) {
              return;
            }
            final authAttempt = _resetState();
            try {
              final started = await widget.startAuth(widget.config.op);
              if (!started) {
                return;
              }
            } catch (e) {
              await _handleAuthFailure(
                authAttempt,
                e,
                'start account authentication',
              );
              return;
            }
            if (!mounted ||
                authAttempt != _authAttempt ||
                widget.curOP.value != widget.config.op) {
              return;
            }
            _beginQueryState(authAttempt);
          },
        ),
        Obx(() {
          if (widget.curOP.isNotEmpty &&
              widget.curOP.value != widget.config.op) {
            _failedMsg = '';
          }
          final authAttempt = _authAttempt;
          final authUrl = _url;
          return Offstage(
            offstage:
                _failedMsg.isEmpty && widget.curOP.value != widget.config.op,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.center,
              children: [
                if (_stateMsg.isNotEmpty && _failedMsg.isEmpty)
                  Padding(
                    padding: const EdgeInsets.only(top: 8.0),
                    child: OidcAuthStatus(
                      message: translate(_stateMsg),
                      browserFallbackPrompt: translate(
                        "Browser didn't open? Use the url below to sign in.",
                      ),
                      authUrl: authUrl,
                      copyLabel: translate('Copy to clipboard'),
                      onCopy: authUrl.isEmpty
                          ? null
                          : () => _runCurrentAuthUrlAction(
                                authAttempt,
                                authUrl,
                                _copyAuthUrl,
                              ),
                    ),
                  ),
                if (_failedMsg.isNotEmpty)
                  Padding(
                    padding: const EdgeInsets.only(top: 8.0),
                    child: Builder(builder: (context) {
                      final errorColor = Theme.of(context).colorScheme.error;
                      final bgColor = Theme.of(context)
                          .colorScheme
                          .errorContainer
                          .withOpacity(0.3);
                      return Container(
                        padding: const EdgeInsets.symmetric(
                            horizontal: 8.0, vertical: 6.0),
                        decoration: BoxDecoration(
                          color: bgColor,
                          borderRadius: BorderRadius.circular(4.0),
                        ),
                        child: Row(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            Icon(Icons.error_outline,
                                color: errorColor, size: 16),
                            const SizedBox(width: 6),
                            Flexible(
                              child: SelectableText(
                                translate(_failedMsg),
                                style:
                                    DefaultTextStyle.of(context).style.copyWith(
                                          fontSize: 13,
                                          color: errorColor,
                                        ),
                              ),
                            ),
                          ],
                        ),
                      );
                    }),
                  ),
              ],
            ),
          );
        }),
      ],
    );
  }
}

class LoginWidgetOP extends StatelessWidget {
  final List<ConfigOP> ops;
  final RxString curOP;
  final Function(Map<String, dynamic>) cbLogin;
  final Future<bool> Function(String) startAuth;
  final Future<bool> Function(String) cancelAuth;
  final bool Function() canStartAuth;

  LoginWidgetOP({
    Key? key,
    required this.ops,
    required this.curOP,
    required this.cbLogin,
    required this.startAuth,
    required this.cancelAuth,
    required this.canStartAuth,
  }) : super(key: key);

  @override
  Widget build(BuildContext context) {
    var children = ops
        .map((op) => [
              WidgetOP(
                config: op,
                curOP: curOP,
                cbLogin: cbLogin,
                startAuth: startAuth,
                cancelAuth: cancelAuth,
                canStartAuth: canStartAuth,
              ),
              const Divider(
                indent: 5,
                endIndent: 5,
              )
            ])
        .expand((i) => i)
        .toList();
    if (children.isNotEmpty) {
      children.removeLast();
    }
    return SingleChildScrollView(
        child: Container(
            width: 200,
            child: Column(
              mainAxisSize: MainAxisSize.min,
              mainAxisAlignment: MainAxisAlignment.spaceAround,
              children: children,
            )));
  }
}

class LoginWidgetUserPass extends StatelessWidget {
  final TextEditingController username;
  final TextEditingController pass;
  final String? usernameMsg;
  final String? passMsg;
  final bool isInProgress;
  final RxString curOP;
  final Function() onLogin;
  final FocusNode? userFocusNode;
  final bool showLoginButton;
  const LoginWidgetUserPass({
    Key? key,
    this.userFocusNode,
    this.showLoginButton = true,
    required this.username,
    required this.pass,
    required this.usernameMsg,
    required this.passMsg,
    required this.isInProgress,
    required this.curOP,
    required this.onLogin,
  }) : super(key: key);

  @override
  Widget build(BuildContext context) {
    return Padding(
        padding: EdgeInsets.all(0),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.center,
          children: [
            const SizedBox(height: 8.0),
            DialogTextField(
                title: translate(DialogTextField.kUsernameTitle),
                controller: username,
                focusNode: userFocusNode,
                prefixIcon: DialogTextField.kUsernameIcon,
                errorText: usernameMsg),
            PasswordWidget(
              controller: pass,
              autoFocus: false,
              reRequestFocus: true,
              errorText: passMsg,
            ),
            SizedBox(
              height: 4,
              child: isInProgress ? const LinearProgressIndicator() : null,
            ),
            if (showLoginButton) ...[
              const SizedBox(height: 12),
              FittedBox(
                child: SizedBox(
                  height: 38,
                  width: 200,
                  child: Obx(() => ElevatedButton(
                        onPressed: curOP.value.isEmpty && !isInProgress
                            ? () => onLogin()
                            : null,
                        child: Text(translate('Login'),
                            style: const TextStyle(fontSize: 16)),
                      )),
                ),
              ),
            ],
          ],
        ));
  }
}

const kAuthReqTypeOidc = 'oidc/';

Future<bool?>? _activeLoginDialog;

String get _currentLoginToken => bind.mainGetLocalOption(key: 'access_token');

Future<bool?> loginDialog() {
  final activeDialog = _activeLoginDialog;
  if (activeDialog != null) {
    return activeDialog;
  }
  final dialog = _openLoginDialogOnce();
  _activeLoginDialog = dialog;
  return dialog;
}

Future<bool?> _openLoginDialogOnce() async {
  try {
    return await _openLoginDialog();
  } finally {
    _activeLoginDialog = null;
  }
}

Future<bool?> _openLoginDialog() async {
  final hideAccountPasswordLogin =
      bind.mainGetBuildinOption(key: kOptionHideAccountPasswordLogin) == 'Y';
  var username =
      TextEditingController(text: UserModel.getLocalUserInfo()?['name'] ?? '');
  var password = TextEditingController();
  final userFocusNode = FocusNode();
  var active = true;
  final initialToken = _currentLoginToken;
  bool sessionChanged() => _currentLoginToken != initialToken;
  Timer? focusTimer;
  if (!hideAccountPasswordLogin) {
    userFocusNode.requestFocus();
    focusTimer = Timer(const Duration(milliseconds: 100), () {
      if (active && username.text.isEmpty && password.text.isEmpty) {
        userFocusNode.requestFocus();
      }
    });
  }

  String? usernameMsg;
  String? passwordMsg;
  String? providerError;
  Future<bool?>? webVerification;
  var isInProgress = false;
  final oidcAuth = _OidcAuthController();
  final curOP = oidcAuth.curOP;
  // Track hover state for the close icon
  bool isCloseHovered = false;

  final loginOptions = [].obs;
  final loginOptionsError = Rxn<Object>();
  final loginOptionsInProgress = hideAccountPasswordLogin.obs;
  fetchLoginOptions() async {
    if (!active) return;
    loginOptionsInProgress.value = true;
    try {
      final options = await UserModel.queryOidcLoginOptions();
      if (!active) return;
      loginOptions.value = options;
      loginOptionsError.value = null;
    } catch (e) {
      if (!active) return;
      debugPrint('Could not load login options: ${e.runtimeType}');
      loginOptionsError.value = e;
    } finally {
      if (active) loginOptionsInProgress.value = false;
    }
  }

  Future.delayed(Duration.zero, fetchLoginOptions);

  // Register once. Hover and validation rebuilds must not add listeners.
  late StateSetter redraw;
  username.addListener(() {
    if (active && usernameMsg != null) redraw(() => usernameMsg = null);
  });
  password.addListener(() {
    if (active && passwordMsg != null) redraw(() => passwordMsg = null);
  });

  final res = await gFFI.dialogManager.show<bool>((setState, close, context) {
    redraw = setState;
    onDialogCancel() {
      active = false;
      close(false);
    }

    handleLoginResponse(LoginResponse resp,
        void Function([dynamic])? close) async {
      if (!active) return;
      switch (resp.type) {
        case HttpType.kAuthResTypeToken:
          if (resp.access_token?.isNotEmpty ?? false) {
            if (active) close?.call(true);
            return;
          }
          passwordMsg = translate('Invalid login response');
          break;
        case HttpType.kAuthResTypeEmailCheck:
          bool? isEmailVerification;
          if (resp.tfa_type == null ||
              resp.tfa_type == HttpType.kAuthResTypeEmailCheck) {
            isEmailVerification = true;
          } else if (resp.tfa_type == HttpType.kAuthResTypeTfaCheck) {
            isEmailVerification = false;
          } else {
            passwordMsg = translate('Invalid login response');
          }
          if (isEmailVerification != null) {
            setState(() => isInProgress = false);
            focusTimer?.cancel();
            FocusManager.instance.primaryFocus?.unfocus();
            if (isWeb) {
              // The first overlay steals selection from web verification
              // fields. Close it, but keep the original login Future alive.
              close?.call(null);
              webVerification = verificationCodeDialog(
                  resp.user, resp.secret, isEmailVerification);
              return;
            }
            final verified = await verificationCodeDialog(
                resp.user, resp.secret, isEmailVerification);
            if (active) {
              if (verified == true) {
                close?.call(true);
              } else if (sessionChanged()) {
                onDialogCancel();
              }
            }
          }
          break;
        default:
          passwordMsg = translate('Invalid login response');
          break;
      }
    }

    onLogin() async {
      if (!active || curOP.value.isNotEmpty || isInProgress) {
        return;
      }
      // validate
      if (username.text.trim().isEmpty) {
        setState(() => usernameMsg = translate('Username missed'));
        return;
      }
      if (password.text.isEmpty) {
        setState(() => passwordMsg = translate('Password missed'));
        return;
      }
      curOP.value = 'rustdesk';
      setState(() {
        providerError = usernameMsg = passwordMsg = null;
        isInProgress = true;
      });
      try {
        final resp = await gFFI.userModel.login(
            LoginRequest(
                username: username.text.trim(),
                password: password.text,
                id: await bind.mainGetMyId(),
                uuid: await bind.mainGetUuid(),
                autoLogin: true,
                type: HttpType.kAuthReqTypeAccount),
            isCurrent: () => active && !sessionChanged());
        if (!active) return;
        if (resp == null) {
          onDialogCancel();
          return;
        }
        await handleLoginResponse(resp, close);
      } catch (err) {
        if (active && sessionChanged()) {
          onDialogCancel();
        } else {
          passwordMsg = _loginError(err);
        }
      } finally {
        if (active) {
          curOP.value = '';
          setState(() => isInProgress = false);
        }
      }
    }

    thirdAuthWidget() => Obx(() {
          final error = loginOptionsError.value;
          final inProgress = loginOptionsInProgress.value;
          if (error != null) {
            return Column(
              children: [
                const SizedBox(height: 8.0),
                // NOT use Offstage to wrap LinearProgressIndicator
                if (inProgress) const LinearProgressIndicator(),
                if (!inProgress && error is! RequestException)
                  Text(
                    translate('network_error_tip'),
                    style: const TextStyle(fontSize: 12),
                    textAlign: TextAlign.center,
                  ),
                TextButton(
                  style: TextButton.styleFrom(
                    foregroundColor: Theme.of(context).colorScheme.primary,
                  ),
                  onPressed: inProgress ? null : fetchLoginOptions,
                  child: Text(translate('Retry')),
                ),
                if (!inProgress)
                  SelectableText(
                    error.toString(),
                    style: const TextStyle(fontSize: 11, color: Colors.red),
                    textAlign: TextAlign.center,
                  ),
              ],
            );
          }
          if (hideAccountPasswordLogin && loginOptions.isEmpty) {
            return Column(children: [
              if (inProgress)
                const LinearProgressIndicator()
              else
                Text(translate('username-login-disabled-oidc-unavailable')),
            ]);
          }
          return Offstage(
            offstage: loginOptions.isEmpty,
            child: Column(
              children: [
                const SizedBox(
                  height: 8.0,
                ),
                if (!hideAccountPasswordLogin)
                  Center(
                      child: Text(
                    translate('or'),
                    style: TextStyle(fontSize: 16),
                  )),
                const SizedBox(
                  height: 8.0,
                ),
                LoginWidgetOP(
                  ops: loginOptions
                      .map((e) => ConfigOP(op: e['name'], icon: e['icon']))
                      .toList(),
                  curOP: curOP,
                  startAuth: (op) {
                    if (active) setState(() => providerError = passwordMsg = null);
                    return oidcAuth.start(op);
                  },
                  cancelAuth: oidcAuth.cancelCurrent,
                  canStartAuth: oidcAuth.canStart,
                  cbLogin: (Map<String, dynamic> authBody) async {
                    if (!active) return;
                    final LoginResponse resp;
                    try {
                      // Rust has already committed this session. Ignore a
                      // queued result from an earlier, replaced session.
                      if (!isWeb &&
                          authBody['type'] == HttpType.kAuthResTypeToken &&
                          authBody['access_token'] is String &&
                          (authBody['access_token'] as String).isNotEmpty &&
                          authBody['access_token'] !=
                              bind.mainGetLocalOption(key: 'access_token')) {
                        return;
                      }
                      resp =
                          gFFI.userModel.getLoginResponseFromAuthBody(authBody);
                    } catch (e) {
                      debugPrint('Invalid OIDC response (${e.runtimeType})');
                      if (active) {
                        curOP.value = '';
                        setState(() => providerError = _loginError(e));
                      }
                      return;
                    }
                    await handleLoginResponse(resp, close);
                    if (active && passwordMsg != null) {
                      setState(() {
                        providerError = passwordMsg;
                        passwordMsg = null;
                      });
                    }
                  },
                ),
              ],
            ),
          );
        });

    final android = MyTheme.usesAndroidControls(context);
    Widget desktopTitle() => Row(
      mainAxisAlignment: MainAxisAlignment.spaceBetween,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(
          translate('Login'),
        ).marginOnly(top: MyTheme.dialogPadding),
        MouseRegion(
          onEnter: (_) => setState(() => isCloseHovered = true),
          onExit: (_) => setState(() => isCloseHovered = false),
          child: InkWell(
            child: Icon(
              Icons.close,
              size: 25,
              // No need to handle the branch of null.
              // Because we can ensure the color is not null when debug.
              color: isCloseHovered
                  ? Colors.white
                  : Theme.of(context)
                      .textTheme
                      .titleLarge
                      ?.color
                      ?.withOpacity(0.55),
            ),
            onTap: onDialogCancel,
            hoverColor: Colors.red,
            borderRadius: BorderRadius.circular(5),
          ),
        ).marginOnly(top: 10, right: 15),
      ],
    );
    final titlePadding = EdgeInsets.fromLTRB(MyTheme.dialogPadding, 0, 0, 0);

    return CustomAlertDialog(
      title: android ? Text(translate('Login')) : desktopTitle(),
      titlePadding: android ? null : titlePadding,
      contentBoxConstraints: android
          ? const BoxConstraints(maxWidth: 380)
          : const BoxConstraints(minWidth: 400),
      content: Column(
        crossAxisAlignment: CrossAxisAlignment.center,
        children: [
          if (!android) const SizedBox(height: 8),
          if (!hideAccountPasswordLogin)
            LoginWidgetUserPass(
              username: username,
              pass: password,
              usernameMsg: usernameMsg,
              passMsg: passwordMsg,
              isInProgress: isInProgress,
              curOP: curOP,
              onLogin: onLogin,
              userFocusNode: userFocusNode,
              showLoginButton: !android,
            ),
          thirdAuthWidget(),
          if (providerError != null)
            Semantics(
              liveRegion: true,
              child: Text(providerError!,
                  style: TextStyle(color: Theme.of(context).colorScheme.error)),
            ),
        ],
      ),
      actions: android
          ? [
              TextButton(
                onPressed: onDialogCancel,
                child: Text(translate('Cancel')),
              ),
              if (!hideAccountPasswordLogin)
                Obx(() => TextButton(
                      onPressed: curOP.value.isEmpty && !isInProgress
                          ? onLogin
                          : null,
                      child: Text(translate('Login')),
                    )),
            ]
          : null,
      onCancel: onDialogCancel,
      onSubmit: hideAccountPasswordLogin ? null : onLogin,
    );
  }).whenComplete(() {
    active = false;
    focusTimer?.cancel();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      userFocusNode.dispose();
      username.dispose();
      password.dispose();
    });
    return oidcAuth.close();
  });

  final result = webVerification == null ? res : await webVerification;
  if (result == true && (!isDesktop || desktopType == DesktopType.main)) {
    try {
      await UserModel.updateOtherModels();
    } catch (_) {
      // Account-data refresh must not discard a successful authentication.
      debugPrint('Failed to refresh account data after login');
    }
  }

  return result;
}

String _loginError(Object error) {
  if (error is RequestException && error.cause.trim().isNotEmpty) {
    return translate(error.cause.trim());
  }
  if (error is TimeoutException) return translate('Timeout');
  if (error is FormatException || error is RequestException) {
    return translate('Invalid login response');
  }
  return translate('network_error_tip');
}

Future<bool?> verificationCodeDialog(
    UserPayload? user, String? secret, bool isEmailVerification) async {
  var active = true;
  var isInProgress = false;
  String? errorText;

  final code = TextEditingController();
  final email = isEmailVerification && user?.email != null
      ? TextEditingController(text: user!.email)
      : null;
  final initialToken = _currentLoginToken;
  bool sessionChanged() => _currentLoginToken != initialToken;

  final res = await gFFI.dialogManager.show<bool>((setState, close, context) {
    void cancel() {
      active = false;
      close();
    }

    void onVerify() async {
      if (!active || isInProgress) return;
      setState(() {
        isInProgress = true;
        errorText = null;
      });
      try {
        final resp = await gFFI.userModel.login(
            LoginRequest(
                verificationCode: code.text,
                tfaCode: isEmailVerification ? null : code.text,
                secret: secret,
                username: user?.name,
                id: await bind.mainGetMyId(),
                uuid: await bind.mainGetUuid(),
                autoLogin: true,
                type: HttpType.kAuthReqTypeEmailCode),
            isCurrent: () => active && !sessionChanged());
        if (!active) return;
        if (resp == null) {
          cancel();
          return;
        }
        if (resp.type == HttpType.kAuthResTypeToken &&
            (resp.access_token?.isNotEmpty ?? false)) {
          close(true);
          return;
        }
        errorText = translate('Invalid login response');
      } catch (err) {
        if (!active) return;
        if (sessionChanged()) {
          cancel();
          return;
        }
        errorText = _loginError(err);
      }
      setState(() => isInProgress = false);
    }

    void clearError() {
      if (active && errorText != null) setState(() => errorText = null);
    }

    final codeField = isEmailVerification
        ? DialogEmailCodeField(
            controller: code,
            errorText: errorText,
            readyCallback: onVerify,
            onChanged: clearError,
          )
        : Dialog2FaField(
            controller: code,
            errorText: errorText,
            readyCallback: onVerify,
            onChanged: clearError,
          );

    getOnSubmit() => !isInProgress && codeField.isReady ? onVerify : null;

    return CustomAlertDialog(
        title: Text(translate("Verification code")),
        contentBoxConstraints: BoxConstraints(maxWidth: 300),
        content: Column(
          children: [
            if (email != null) ...[
              TextField(
                decoration: const InputDecoration(
                    labelText: "Email", prefixIcon: Icon(Icons.email)),
                readOnly: true,
                controller: email,
              ).workaroundFreezeLinuxMint(),
              const SizedBox(height: 8),
            ],
            codeField,
            if (isInProgress) const LinearProgressIndicator(),
          ],
        ),
        onCancel: cancel,
        onSubmit: getOnSubmit(),
        actions: [
          dialogButton("Cancel", onPressed: cancel, isOutline: true),
          dialogButton("Verify", onPressed: getOnSubmit()),
        ]);
  }).whenComplete(() {
    active = false;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      code.dispose();
      email?.dispose();
    });
  });
  return res;
}

void logOutConfirmDialog() {
  gFFI.dialogManager.show((setState, close, context) {
    submit() {
      close();
      gFFI.userModel.logOut();
    }

    return CustomAlertDialog(
      content: Text(translate("logout_tip")),
      actions: [
        dialogButton(translate("Cancel"), onPressed: close, isOutline: true),
        dialogButton(translate("OK"), onPressed: submit),
      ],
      onSubmit: submit,
      onCancel: close,
    );
  });
}
