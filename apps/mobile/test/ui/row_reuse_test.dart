import 'package:flutter_test/flutter_test.dart';
import 'package:timezone/timezone.dart' as tz;
import 'package:velvet/src/rust/api/types.dart';
import 'package:velvet/src/ui/home/held.dart';
import 'package:velvet/src/ui/home/task_row.dart';

import '../support/fake_engine.dart';
import '../support/pump_app.dart';

/// A change brings every task as a new object; only the rows that show
/// something else may be built again.
void main() {
  final list = summary('My Tasks', open: 2);

  // Never const: the core's answers are new objects every time.
  TaskItemDto eggs({List<String>? tags}) => item(
    'Eggs',
    when: WhenDto.at(DateTime.utc(2026, 12, 4, 15).millisecondsSinceEpoch),
    tags: tags ?? ['shop'].toList(),
  );

  Future<TestApp> pump(WidgetTester tester) {
    final engine = FakeEngineApi()..listsResult = [list];
    engine.views[list.key] = view(
      list,
      open: [node(item('Milk')), node(eggs())],
    );
    return pumpVelvet(tester, engine);
  }

  Future<void> change(WidgetTester tester, TestApp app, List<TaskItemDto> t) {
    app.engine.views[list.key] = view(list, open: [for (final i in t) node(i)]);
    app.engine.emitChange(1);
    return tester.pumpAndSettle();
  }

  TaskRow row(WidgetTester tester, String title) => tester.widget(
    find.ancestor(of: find.text(title), matching: find.byType(TaskRow)),
  );

  testWidgets('a change builds only the rows that changed', (tester) async {
    final app = await pump(tester);
    final before = row(tester, 'Eggs');
    await change(tester, app, [item('Oat milk', id: 'Milk'), eggs()]);
    expect(find.text('Milk'), findsNothing);
    expect(find.text('Oat milk'), findsOneWidget);
    expect(row(tester, 'Eggs'), same(before));

    await change(tester, app, [
      item('Oat milk', id: 'Milk'),
      eggs(tags: ['shop', 'today']),
    ]);
    expect(row(tester, 'Eggs'), isNot(same(before)));
    expect(find.textContaining('today'), findsOneWidget);
  });

  testWidgets('a new day and another time zone change the labels', (
    tester,
  ) async {
    final app = await pump(tester);
    expect(find.textContaining('Today, 3:00'), findsOneWidget);

    tz.setLocalLocation(tz.getLocation('Europe/Paris'));
    addTearDown(() => tz.setLocalLocation(tz.UTC));
    await change(tester, app, [item('Milk'), eggs()]);
    expect(find.textContaining('Today, 4:00'), findsOneWidget);

    app.clock.set(testNow.add(const Duration(days: 1)));
    await change(tester, app, [item('Milk'), eggs()]);
    expect(find.textContaining('Yesterday, 4:00'), findsOneWidget);
  });

  test('tasks are the same only when every field is', () {
    RepeatRuleDto rule({
      FreqDto freq = FreqDto.weekly,
      int interval = 1,
      List<WeekdayDto>? weekdays,
      RepeatEndDto end = const RepeatEndDto.never(),
    }) => RepeatRuleDto(
      freq: freq,
      interval: interval,
      weekdays: weekdays ?? [WeekdayDto.mon].toList(),
      end: end,
    );
    TaskItemDto t({
      String title = 'a',
      String details = '',
      WhenDto? when,
      bool overdue = false,
      String? deadline,
      bool starred = false,
      bool completed = false,
      int? completedAt,
      ListKeyDto list = const ListKeyDto.myTasks(),
      RepeatRuleDto? repeat,
      WhenDto? next,
      String? repeatText,
      int? nag,
      String? priority,
      List<String>? tags,
    }) => item(
      title,
      id: 'id',
      details: details,
      when: when,
      overdue: overdue,
      deadline: deadline,
      starred: starred,
      completed: completed,
      completedAt: completedAt,
      list: list,
      repeat: repeat,
      next: next,
      repeatText: repeatText,
      nag: nag,
      priority: priority,
      tags: tags ?? ['x'].toList(),
    );
    expect(sameTask(t(), t()), isTrue);
    expect(sameTask(t(repeat: rule()), t(repeat: rule())), isTrue);
    for (final other in [
      rule(freq: FreqDto.daily),
      rule(interval: 2),
      rule(weekdays: [WeekdayDto.tue]),
      rule(end: const RepeatEndDto.after(3)),
    ]) {
      expect(sameTask(t(repeat: rule()), t(repeat: other)), isFalse);
    }
    for (final other in [
      t(title: 'b'),
      t(list: const ListKeyDto.named('L')),
      t(repeat: rule()),
      t(details: 'd'),
      t(when: const WhenDto.allDay('2026-12-04')),
      t(overdue: true),
      t(deadline: '2026-12-04'),
      t(starred: true),
      t(completed: true),
      t(completedAt: 1),
      t(next: const WhenDto.allDay('2026-12-05')),
      t(repeatText: 'every monday'),
      t(nag: 15),
      t(priority: 'H'),
      t(tags: []),
      t(tags: ['y']),
    ]) {
      expect(sameTask(t(), other), isFalse, reason: '$other');
      expect(sameTask(other, t()), isFalse);
    }
  });
}
