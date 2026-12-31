#pragma once

#include <QColor>
#include <QDBusVariant>
#include <QJsonObject>
#include <QFileSystemWatcher>
#include <QFont>
#include <QList>
#include <QObject>
#include <QString>

#include <optional>

struct Palette {
    QString name;
    bool dark = true;
    QColor base;      // window background
    QColor mantle;    // side columns
    QColor crust;     // deepest background
    QColor surface;   // selection fill
    QColor overlay;   // borders and rules; never text
    QColor text;
    QColor subtext;   // secondary text, readable on base, mantle and surface
    QColor muted;     // tertiary text, readable on base and mantle only
    QColor accent;    // directories, focus
    QColor red;
    QColor green;
    QColor yellow;
    QColor orange;
    QColor magenta;
    QColor cyan;

    // Where a theme departs from the roles above; settle() derives the rest.
    QColor card;       // popup background; mantle by default
    QColor directory;  // folder names; accent by default
    QColor path;       // folder part of the header path; accent by default
    QColor badge;      // mode badge; magenta by default
    QColor key;        // key names; yellow by default
    QColor keyFill;    // keycap behind key names; unset draws them bare
    bool cursorRing = true; // outline on the active cursor row
    QString syntax;    // KSyntaxHighlighting theme for text previews; empty picks a default

    static Palette mocha();
    static Palette latte();
    static Palette layered(bool dark);
    static Palette fromBase16(const QJsonObject &scheme, const QString &name);

    // Backgrounds behind highlighted search matches and mode badges.
    QColor searchTint(const QColor &bg) const { return mix(bg, yellow, 0.16); }
    QColor badgeTint(const QColor &bg, const QColor &color) const { return mix(bg, color, 0.16); }

    // Every color that is drawn as text, paired with each background it is drawn on.
    struct TextRole {
        QString name;
        QColor fg;
        QColor bg;
    };
    QList<TextRole> textRoles() const;

    static QColor mix(const QColor &a, const QColor &b, double t);
    static double contrast(const QColor &a, const QColor &b);
    // `fg` moved toward `toward` just far enough to reach `ratio` against every background.
    static QColor readable(const QColor &fg, const QList<QColor> &backgrounds, const QColor &toward, double ratio = 4.6);

private:
    void settle();
};

enum class ThemeMode { Auto, Dark, Light, Layered };

// Process-wide theme. Follows, in order: an explicit `set theme` override, the
// Stylix base16 palette in ~/.config/stylix/palette.json, and the portal's
// light/dark preference. `set theme layered` follows only the portal.
class Theme : public QObject {
    Q_OBJECT
public:
    static Theme &instance();
    static const Palette &p() { return instance().m_palette; }

    void init();
    void setMode(ThemeMode mode);
    ThemeMode mode() const { return m_mode; }

    QFont font() const { return m_font; }
    // For code previews and keycaps; the same as font() unless the theme pairs two fonts.
    QFont codeFont() const;
    // An explicit family, used for all text whatever the theme.
    void setFontFamily(const QString &family);
    // The configured size, which zoom-reset returns to. A remembered zoom still
    // wins unless `forgetZoom` is set.
    void setFontSize(double points, bool forgetZoom = false);
    // Zoom is remembered in state.json across restarts.
    void zoom(double deltaPoints);
    void resetZoom();
    void restoreZoom();
    double defaultFontSize() const { return m_defaultSize; }
    int rowHeight() const;

signals:
    void changed();

private slots:
    void onPortalSettingChanged(const QString &ns, const QString &key, const QDBusVariant &value);

private:
    Theme() = default;
    void rebuild();
    void applyFontSize(double points);
    void applyFamilies();
    void applyToApplication();
    void watchStylix();

    Palette m_palette = Palette::mocha();
    ThemeMode m_mode = ThemeMode::Auto;
    int m_portalScheme = 0; // 0 no preference, 1 dark, 2 light
    QFont m_font;
    QString m_systemFamily;
    QString m_chosenFamily; // from `set font`
    QString m_codeFamily;   // empty when code shares m_font
    double m_defaultSize = 10.5;
    std::optional<double> m_zoomed;
    QFileSystemWatcher m_watcher;
    QString m_stylixPath;
};

QString cssColor(const QColor &c);
