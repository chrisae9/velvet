// The account's subscription: where it stands, and a button to the server's
// web page, where it is ordered and managed. The words come from the core.

import 'dart:async';

import 'package:flutter/material.dart';

import '../../rust/api/types.dart';
import '../common/inline_error.dart';
import '../scope.dart';

/// [onReturn] runs when the person comes back from the page: the subscription
/// may have changed.
class SubscriptionPanel extends StatefulWidget {
  const SubscriptionPanel({
    super.key,
    required this.subscription,
    required this.onReturn,
    this.showText = true,
  });

  final SubscriptionDto subscription;
  final VoidCallback onReturn;

  /// False where the sentence is already on the screen.
  final bool showText;

  @override
  State<SubscriptionPanel> createState() => _SubscriptionPanelState();
}

class _SubscriptionPanelState extends State<SubscriptionPanel> {
  late final AppLifecycleListener _lifecycle;
  bool _opened = false;
  bool _failed = false;

  @override
  void initState() {
    super.initState();
    _lifecycle = AppLifecycleListener(
      onResume: () {
        if (!_opened) return;
        _opened = false;
        widget.onReturn();
      },
    );
  }

  @override
  void dispose() {
    _lifecycle.dispose();
    super.dispose();
  }

  Future<void> _open(String page) async {
    final io = VelvetScope.of(context).io;
    setState(() => _failed = false);
    _opened = true;
    try {
      await io.openUrl(Uri.parse(page));
    } on Object {
      _opened = false;
      if (mounted) setState(() => _failed = true);
    }
  }

  @override
  Widget build(BuildContext context) {
    final s = widget.subscription;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      mainAxisSize: MainAxisSize.min,
      children: [
        if (widget.showText) Text(s.text),
        if ((s.button, s.page) case (final button?, final page?)) ...[
          if (widget.showText) const SizedBox(height: 8),
          OutlinedButton(
            onPressed: () => unawaited(_open(page)),
            child: Text(button),
          ),
          if (_failed) InlineError("Couldn't open $page"),
        ],
      ],
    );
  }
}

/// The button alone, for a sync that is paused for want of a subscription. It
/// asks the server which one; nothing until it answers.
class SubscriptionOffer extends StatefulWidget {
  const SubscriptionOffer({super.key});

  @override
  State<SubscriptionOffer> createState() => _SubscriptionOfferState();
}

class _SubscriptionOfferState extends State<SubscriptionOffer> {
  SubscriptionDto? _subscription;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) => unawaited(_load()));
  }

  Future<void> _load() async {
    if (!mounted) return;
    try {
      final me = await VelvetScope.of(context).accounts.me();
      if (mounted) setState(() => _subscription = me.subscription);
    } on Object {
      // The status above says that sync is paused; Sync now tries again.
    }
  }

  /// Subscribed, perhaps: a sync finds out.
  void _returned() {
    unawaited(VelvetScope.of(context).sync.syncNow(reason: 'subscription'));
    unawaited(_load());
  }

  @override
  Widget build(BuildContext context) => switch (_subscription) {
    final s? => SubscriptionPanel(
      subscription: s,
      onReturn: _returned,
      showText: false,
    ),
    null => const SizedBox.shrink(),
  };
}
