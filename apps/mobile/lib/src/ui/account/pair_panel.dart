// Set up another device: "Show a setup code" shows it as a QR and as text with
// Copy and a countdown (10 minutes). Once the new device has used it, this
// asks for the number that one shows; only then is it linked. The port of the
// web's `PairPanel.tsx`, copy included. The code goes on Hide, on expiry and
// when the screen is left (dispose), and nothing can be linked with it then.

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:qr_flutter/qr_flutter.dart';

import '../../account/account_service.dart' show AccountService, PairCodeResult;
import '../../rust/api/types.dart';
import '../common/copy_secret.dart';
import '../common/inline_error.dart';
import '../scope.dart';
import 'password_prompt.dart' show passwordErrorText;

/// How often each side of a device being linked asks.
const linkPollEvery = Duration(seconds: 2);

/// A setup code's lifetime, from when it arrived (the spec's 10 minutes).
const pairLifetime = Duration(minutes: 10);

/// How long a code that arrived at [received] has left at [now], from zero
/// to [pairLifetime].
Duration pairLeft(DateTime received, DateTime now) {
  final left = pairLifetime - now.difference(received);
  if (left.isNegative) return Duration.zero;
  return left > pairLifetime ? pairLifetime : left;
}

/// "Expires in N minutes" (rounded up), or null once it has expired.
String? expiresInText(Duration left) {
  if (left <= Duration.zero) return null;
  final n = (left.inMilliseconds + 59999) ~/ 60000;
  return n == 1 ? 'Expires in 1 minute' : 'Expires in $n minutes';
}

class PairPanel extends StatefulWidget {
  const PairPanel({super.key, required this.onHidden, this.disabled = false});

  /// A shown code went away (the device list may have a new device).
  final VoidCallback onHidden;

  /// No code can be made now (the email isn't confirmed).
  final bool disabled;

  @override
  State<PairPanel> createState() => _PairPanelState();
}

class _PairPanelState extends State<PairPanel> {
  PairCodeResult? _shown;
  bool _busy = false;
  LinkStateDto _link = const LinkStateDto.open();
  late AccountService _accounts;

  /// What became of the last code.
  String? _said;
  String? _error;
  Timer? _tick;
  Timer? _poll;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _accounts = VelvetScope.of(context).accounts;
  }

  @override
  void dispose() {
    _stop(deny: true);
    super.dispose();
  }

  Future<void> _show() async {
    setState(() {
      _busy = true;
      _error = null;
      _said = null;
    });
    try {
      final r = await _accounts.pairCode();
      if (!mounted) {
        unawaited(_accounts.linkDeny(r.code).catchError((_) {}));
        return;
      }
      setState(() {
        _shown = r;
        _link = const LinkStateDto.open();
      });
      _tick?.cancel();
      _again();
      _tick = Timer.periodic(const Duration(seconds: 1), (_) => _ticked());
    } on Object catch (e) {
      if (mounted) setState(() => _error = passwordErrorText(e));
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  void _ticked() {
    final shown = _shown;
    if (shown == null || !mounted || _link is LinkStateDto_Linking) return;
    final now = VelvetScope.of(context).clock.now();
    if (pairLeft(shown.receivedAt, now) == Duration.zero) {
      _hide(said: 'This code has expired.');
    } else {
      setState(() {});
    }
  }

  /// Asks how far the new device got, and again until the code is gone.
  void _again() => _poll = Timer(linkPollEvery, () async {
    final shown = _shown;
    if (shown == null) return;
    try {
      final next = await _accounts.linkState(shown.code);
      if (!mounted || !identical(_shown, shown)) return;
      if (next is LinkStateDto_Linked) {
        _hide(said: 'Device linked.', deny: false);
      } else {
        setState(() => _link = next);
        _again();
      }
    } on Object catch (e) {
      if (mounted && identical(_shown, shown)) _failed(e);
    }
  });

  Future<void> _choose(int number) async {
    final shown = _shown!;
    setState(() => _busy = true);
    try {
      await _accounts.linkChoose(shown.code, number);
      if (mounted) setState(() => _link = const LinkStateDto.linking());
    } on Object catch (e) {
      if (mounted) _failed(e);
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  void _failed(Object e) {
    _hide(deny: false);
    setState(() => _error = passwordErrorText(e));
  }

  /// The code goes; with [deny], nothing can be linked with it any more (once
  /// a number was chosen, the server goes on).
  void _stop({required bool deny}) {
    _tick?.cancel();
    _poll?.cancel();
    final shown = _shown;
    _shown = null;
    if (deny && shown != null) {
      unawaited(_accounts.linkDeny(shown.code).catchError((_) {}));
    }
  }

  void _hide({String? said, bool deny = true}) {
    setState(() {
      _stop(deny: deny);
      _said = said;
    });
    widget.onHidden();
  }

  @override
  Widget build(BuildContext context) {
    final scope = VelvetScope.of(context);
    final shown = _shown;
    final left = shown == null
        ? null
        : expiresInText(pairLeft(shown.receivedAt, scope.clock.now()));
    if (shown == null || left == null) {
      return Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(
            'Your new device signs in and gets your encryption key, with '
            'nothing to type.',
            style: Theme.of(context).textTheme.bodyMedium?.copyWith(
              color: Theme.of(context).colorScheme.onSurfaceVariant,
            ),
          ),
          if (_said case final said?)
            Padding(
              padding: const EdgeInsets.only(top: 8),
              child: Semantics(liveRegion: true, child: Text(said)),
            ),
          const SizedBox(height: 8),
          OutlinedButton(
            onPressed: _busy || widget.disabled ? null : _show,
            child: const Text('Show a setup code'),
          ),
          if (_error case final e?) InlineError(e),
        ],
      );
    }
    final link = _link;
    if (link is LinkStateDto_Linking) {
      return Semantics(liveRegion: true, child: const Text('Linking…'));
    }
    if (link is LinkStateDto_Asks) return _asks(link);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        const Text('Scan this code on your new device, or paste it there.'),
        const SizedBox(height: 8),
        Center(
          child: Semantics(
            label: 'QR code of the setup code',
            image: true,
            child: QrImageView(
              data: shown.code,
              size: 220,
              errorCorrectionLevel: QrErrorCorrectLevel.M,
              // Dark on white in either theme, for any scanner.
              backgroundColor: Colors.white,
              padding: const EdgeInsets.all(12),
            ),
          ),
        ),
        const SizedBox(height: 8),
        SelectableText(shown.code, key: const ValueKey('setup-code')),
        Align(
          alignment: AlignmentDirectional.centerStart,
          child: CopyButton(
            key: const ValueKey('copy-setup-code'),
            text: shown.code,
            secret: true,
          ),
        ),
        Row(
          children: [
            Expanded(
              child: Text(
                left,
                style: Theme.of(context).textTheme.bodyMedium?.copyWith(
                  color: Theme.of(context).colorScheme.onSurfaceVariant,
                ),
              ),
            ),
            TextButton(onPressed: _hide, child: const Text('Hide')),
          ],
        ),
      ],
    );
  }

  Widget _asks(LinkStateDto_Asks asks) => Column(
    crossAxisAlignment: CrossAxisAlignment.stretch,
    children: [
      Semantics(
        liveRegion: true,
        header: true,
        child: Text(
          'Link this device?',
          style: Theme.of(context).textTheme.titleMedium,
        ),
      ),
      const SizedBox(height: 8),
      Text(
        '${asks.deviceName} wants to join your account. It will be able to see '
        'and change all your tasks.',
      ),
      const SizedBox(height: 8),
      const Text('Choose the number it shows:'),
      const SizedBox(height: 8),
      Row(
        spacing: 8,
        children: [
          for (final n in asks.numbers)
            Expanded(
              child: OutlinedButton(
                onPressed: _busy ? null : () => _choose(n),
                child: Text('$n', style: const TextStyle(fontSize: 22)),
              ),
            ),
        ],
      ),
      Align(
        alignment: AlignmentDirectional.centerEnd,
        child: TextButton(
          onPressed: _busy ? null : _hide,
          child: const Text("Don't link"),
        ),
      ),
    ],
  );
}
