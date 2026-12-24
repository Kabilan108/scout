#include "actions.h"

#include "commands.h"

#include <QImage>
#include <QImageReader>
#include <QPainter>
#include <QPixmap>
#include <QRegularExpression>

#include <algorithm>
#include <cstdlib>

namespace {

const QString kActions = QStringLiteral("actions");
const QString kDivider = QStringLiteral("|");

// Faint edge pixels lose color precision, so only solid ones are judged.
bool isSingleGrey(const QImage &image) {
    constexpr int kTolerance = 8;
    int grey = -1;
    for (int y = 0; y < image.height(); ++y) {
        for (int x = 0; x < image.width(); ++x) {
            const QColor c = image.pixelColor(x, y);
            if (c.alpha() < 128)
                continue;
            if (grey < 0)
                grey = c.red();
            if (std::abs(c.red() - grey) > kTolerance || std::abs(c.green() - grey) > kTolerance ||
                std::abs(c.blue() - grey) > kTolerance)
                return false;
        }
    }
    return grey >= 0;
}

} // namespace

const QStringList &actions::builtinItems() {
    static const QStringList items = {
        QStringLiteral("open"),   QStringLiteral("open-with"),     QStringLiteral("copy"),      QStringLiteral("cut"),
        QStringLiteral("paste"),  QStringLiteral("rename"),        QStringLiteral("trash"),     QStringLiteral("copy-path"),
        QStringLiteral("create-folder"), QStringLiteral("create"), QStringLiteral("terminal"),  QStringLiteral("toggle-hidden"),
        QStringLiteral("properties")};
    return items;
}

const QStringList &actions::defaultMenu() {
    static const QStringList items =
        QStringLiteral("open open-with | actions | copy cut paste | rename trash copy-path | "
                       "create-folder create terminal toggle-hidden | properties")
            .split(u' ');
    return items;
}

Action actions::parse(const QStringList &args, QString *problem) {
    Action action;
    problem->clear();
    static const QRegularExpression validName(QStringLiteral("^[A-Za-z0-9][A-Za-z0-9_-]*$"));
    const QString name = args.value(0);
    if (!validName.match(name).hasMatch()) {
        *problem = QStringLiteral("action needs a name made of letters, digits, - and _");
        return action;
    }
    if (name == kActions || builtinItems().contains(name)) {
        *problem = QStringLiteral("action %1: that name belongs to a built-in menu item").arg(name);
        return action;
    }
    action.name = name;
    action.label = args.value(1).trimmed();
    if (action.label.isEmpty() || action.label.startsWith(QLatin1String("--"))) {
        *problem = QStringLiteral("action %1 needs a label after its name").arg(name);
        return action;
    }
    int i = 2;
    for (; i < args.size() && args[i].startsWith(QLatin1String("--")); ++i) {
        const QString &option = args[i];
        if (option == QLatin1String("--files-only")) {
            action.filesOnly = true;
        } else if (option == QLatin1String("--confirm")) {
            action.confirm = true;
        } else if (option == QLatin1String("--copy-output")) {
            action.copyOutput = true;
        } else if (option == QLatin1String("--icon")) {
            action.icon = expandHome(args.value(++i));
            if (!action.icon.startsWith(u'/')) {
                *problem = QStringLiteral("action %1: --icon needs an image path starting with / or ~/").arg(name);
                return action;
            }
        } else {
            *problem = QStringLiteral("action %1: unknown option %2").arg(name, option);
            return action;
        }
    }
    for (const QString &word : args.mid(i))
        action.command << expandHome(word);
    if (action.command.value(0).isEmpty())
        *problem = QStringLiteral("action %1 needs a program to run").arg(name);
    return action;
}

QString actions::checkMenu(const QStringList &items, const QSet<QString> &actionNames) {
    QSet<QString> seen;
    for (const QString &item : items) {
        if (item == kDivider)
            continue;
        if (item != kActions && !builtinItems().contains(item) && !actionNames.contains(item))
            return QStringLiteral("menu: no item or action named %1").arg(item);
        if (seen.contains(item))
            return QStringLiteral("menu lists %1 twice").arg(item);
        seen.insert(item);
    }
    return {};
}

QIcon actions::icon(const QString &path, int size, qreal devicePixelRatio, const QColor &ink) {
    QImageReader reader(path);
    const int pixels = std::max(1, qRound(size * devicePixelRatio));
    if (const QSize natural = reader.size(); natural.isValid())
        reader.setScaledSize(natural.scaled(pixels, pixels, Qt::KeepAspectRatio).expandedTo({1, 1}));
    QImage image = reader.read();
    if (image.isNull())
        return {};
    image = image.scaled(pixels, pixels, Qt::KeepAspectRatio, Qt::SmoothTransformation)
                .convertToFormat(QImage::Format_ARGB32_Premultiplied);
    if (isSingleGrey(image)) {
        QPainter p(&image);
        p.setCompositionMode(QPainter::CompositionMode_SourceIn);
        p.fillRect(image.rect(), ink);
    }
    QPixmap pixmap = QPixmap::fromImage(image);
    pixmap.setDevicePixelRatio(devicePixelRatio);
    return QIcon(pixmap);
}
