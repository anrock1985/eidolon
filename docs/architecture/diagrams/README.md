# Схемы архитектуры

[Обзор](../README.md) · [Инварианты](INVARIANTS.md)

| Задача | Иллюстрации |
|---|---|
| Проследить запуск | [Пути выполнения](runtime.svg) · [Вход](login.svg) · [Зависимости модулей](rust-modules.svg) |
| Проверить карту | [Кодирование](geodata-encoder.svg) · [Поправка высоты](height-correction.svg) |
| Разобрать движение | [Подтверждение](movement.svg) · [Маршрут](pathfinding.svg) · [Точность](arrival.svg) |
| Сопоставить геометрию и решение | [Высота](pathfinding-height.svg) · [Угол](pathfinding-turn.svg) · [Доступность цели](pathfinding-selection.svg) |
| Проверить покрытие | [Обход](district-survey.svg) · [Очередь районов](district-planning.svg) |
| Организовать работу | [Цикл выполнения плана](plan-cycle.svg) |

Для схем Graphviz исходный DOT и опубликованный SVG имеют общее имя. Например, выполните в этом каталоге `dot -Tsvg runtime.dot -o runtime.svg`. Проверьте читаемость подписей, направление стрелок и переходы при отказе. Иллюстрации без DOT редактируются в SVG.
