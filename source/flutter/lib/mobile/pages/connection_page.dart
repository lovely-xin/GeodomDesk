import 'dart:async';

import 'package:auto_size_text_field/auto_size_text_field.dart';
import 'package:flutter/material.dart';
import 'package:flutter_hbb/common/formatter/id_formatter.dart';
import 'package:flutter_hbb/common/widgets/connection_page_title.dart';
import 'package:flutter_hbb/models/state_model.dart';
import 'package:get/get.dart';
import 'package:provider/provider.dart';

import '../../common.dart';
import '../../common/widgets/geodom_update_dialog.dart';
import '../../common/widgets/peer_tab_page.dart';
import '../../common/widgets/autocomplete.dart';
import '../../consts.dart';
import '../../models/model.dart';
import 'home_page.dart';

/// Connection page for connecting to a remote peer.
class ConnectionPage extends StatefulWidget implements PageShape {
  ConnectionPage({Key? key, required this.appBarActions}) : super(key: key);

  @override
  final icon = const Icon(Icons.connected_tv);

  @override
  final title = translate("Connection");

  @override
  final List<Widget> appBarActions;

  @override
  State<ConnectionPage> createState() => _ConnectionPageState();
}

/// State for the connection page.
class _ConnectionPageState extends State<ConnectionPage> {
  final _idController = RemoteIdController();

  StreamSubscription? _uniLinksSubscription;

  @override
  void initState() {
    super.initState();
    if (!isWeb) _uniLinksSubscription = listenUniLinks();
    _idController.init();
    Get.put<IDTextEditingController>(_idController);
  }

  @override
  Widget build(BuildContext context) {
    Provider.of<FfiModel>(context);
    return CustomScrollView(
      slivers: [
        SliverList(
            delegate: SliverChildListDelegate([
          if (!isIOS) Obx(() => _buildUpdateUI(stateGlobal.updateUrl.value)),
          _buildRemoteIDTextField(),
        ])),
        SliverFillRemaining(
          hasScrollBody: true,
          child: PeerTabPage(),
        )
      ],
    ).marginOnly(top: 2, left: 10, right: 10);
  }

  /// Callback for the connect button.
  /// Connects to the selected peer.
  void onConnect() {
    final id = _idController.id;
    if (id.isNotEmpty) connect(context, id);
  }

  Widget _buildUpdateUI(String updateUrl) {
    if (updateUrl.isEmpty) return const SizedBox.shrink();
    final theme = Theme.of(context);
    return Align(
      alignment: Alignment.topCenter,
      child: ConstrainedBox(
        constraints: kMobilePageConstraints,
        child: Padding(
          padding: const EdgeInsets.fromLTRB(2, 8, 2, 0),
          child: Material(
            color: theme.cardColor,
            borderRadius: BorderRadius.circular(13),
            clipBehavior: Clip.antiAlias,
            child: ListTile(
              leading: Icon(Icons.system_update, color: theme.colorScheme.primary),
              title: Text(translate('Download new version')),
              trailing: const Icon(Icons.chevron_right),
              onTap: () => showGeodomUpdateDialogFromCurrent(updateUrl),
            ),
          ),
        ),
      ),
    );
  }

  /// UI for the remote ID TextField.
  /// Search for a peer and connect to it if the id exists.
  Widget _buildRemoteIDTextField() {
    final android = MyTheme.usesAndroidControls(context);
    final scaled = MediaQuery.textScalerOf(context).scale(30);
    final w = SizedBox(
      height: android ? 84.0 + (scaled - 30).clamp(0.0, 60.0) : 84,
      child: Padding(
        padding: const EdgeInsets.symmetric(vertical: 8, horizontal: 2),
        child: Ink(
          decoration: BoxDecoration(
            color: Theme.of(context).cardColor,
            borderRadius: BorderRadius.all(Radius.circular(13)),
          ),
          child: Row(
            children: <Widget>[
              Expanded(
                child: Container(
                  padding: const EdgeInsets.only(left: 16, right: 16),
                  child: RemoteIdAutocomplete(
                    controller: _idController,
                    fieldViewBuilder: (BuildContext context,
                        TextEditingController fieldTextEditingController,
                        FocusNode fieldFocusNode,
                        VoidCallback onFieldSubmitted) {
                      return AutoSizeTextField(
                        controller: fieldTextEditingController,
                        focusNode: fieldFocusNode,
                        minFontSize: 18,
                        autocorrect: false,
                        enableSuggestions: false,
                        keyboardType: TextInputType.visiblePassword,
                        style: TextStyle(
                          color: Theme.of(context).colorScheme.onSurface,
                          fontFamily: 'WorkSans',
                          fontWeight: FontWeight.bold,
                          fontSize: 30,
                        ),
                        decoration: InputDecoration(
                          labelText: translate('Remote ID'),
                          // hintText: 'Enter your remote ID',
                          border: InputBorder.none,
                          helperStyle: const TextStyle(
                            fontWeight: FontWeight.bold,
                            fontSize: 16,
                            color: MyTheme.darkGray,
                          ),
                          labelStyle: TextStyle(
                            fontWeight: FontWeight.w600,
                            fontSize: 16,
                            letterSpacing: 0.2,
                            color: android
                                ? Theme.of(context)
                                    .colorScheme
                                    .onSurface
                                    .withOpacity(.7)
                                : MyTheme.darkGray,
                          ),
                        ),
                        inputFormatters: [IDTextInputFormatter()],
                        onSubmitted: (_) {
                          onConnect();
                        },
                      );
                    },
                  ),
                ),
              ),
              ValueListenableBuilder<TextEditingValue>(
                valueListenable: _idController,
                builder: (context, value, _) => Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    if (value.text.isNotEmpty)
                      IconButton(
                        onPressed: _idController.clear,
                        tooltip: translate('Clear'),
                        icon: const Icon(Icons.clear),
                      ),
                    IconButton(
                      constraints:
                          const BoxConstraints.tightFor(width: 54, height: 54),
                      icon: const Icon(Icons.arrow_forward, size: 30),
                      color: MyTheme.accent,
                      tooltip: translate('Connect'),
                      onPressed: trimID(value.text).isEmpty ? null : onConnect,
                    ),
                  ],
                ),
              ),
            ],
          ),
        ),
      ),
    );
    final child = Column(children: [
      if (isWebDesktop)
        getConnectionPageTitle(context, true)
            .marginOnly(bottom: 10, top: 15, left: 12),
      w
    ]);
    return Align(
        alignment: Alignment.topCenter,
        child: Container(constraints: kMobilePageConstraints, child: child));
  }

  @override
  void dispose() {
    _uniLinksSubscription?.cancel();
    _idController.dispose();

    if (Get.isRegistered<IDTextEditingController>()) {
      Get.delete<IDTextEditingController>();
    }

    super.dispose();
  }
}
