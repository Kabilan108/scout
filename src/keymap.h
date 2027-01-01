#pragma once

#include <QList>
#include <QMap>
#include <QString>
#include <QStringList>

class QKeyEvent;

struct Binding {
    QStringList keys;  // normalized tokens, e.g. {"g", "g"} or {"<C-d>"}
    QString command;   // a command line, e.g. "cd ~/Downloads"
    QString description;
    bool fromConfig = false; // bound by `map` in scout.conf rather than a default
};

struct Continuation {
    QString key;
    QString label;     // description, command, or "+N more" for a prefix
    bool isPrefix = false;
};

// Vim-style multi-key bindings with an optional count prefix ("5j").
class KeyMap {
public:
    struct Result {
        enum Kind { None, Pending, Command } kind = None;
        QString command;
        int count = 0; // 0 means no count was typed
        QStringList keys; // the sequence that ran `command`
    };

    void bind(const QString &sequence, const QString &command, const QString &description = {}, bool fromConfig = false);
    // Changes the description of every binding that runs `command`.
    void describe(const QString &command, const QString &description);
    void unbind(const QString &sequence);
    void clear();

    Result feed(const QString &token);
    // Runs an exact binding that was held back because longer bindings share its prefix.
    Result flush();
    void reset();

    bool isPending() const { return !m_pending.isEmpty() || m_count > 0; }
    bool hasPendingKeys() const { return !m_pending.isEmpty(); }
    bool hasAmbiguousExact() const;
    QString pendingDisplay() const;
    QStringList pendingKeys() const { return m_pending; }
    QList<Continuation> continuations() const;
    QList<Binding> bindings() const { return m_bindings.values(); }
    const Binding *binding(const QString &sequence) const { return exact(parseSequence(sequence)); }
    // What a key runs on its own: nothing was typed before it, and no longer binding starts with it.
    const Binding *alone(const QString &token) const;
    bool isFromConfig(const QString &sequence) const;
    QString keysFor(const QString &command) const;

    static QStringList parseSequence(const QString &sequence);
    static QString normalizeToken(const QString &token);
    // False for names no key event produces, such as <Foo> or <F99>.
    static bool isValidToken(const QString &normalizedToken);
    static QString tokenFor(const QKeyEvent *event);
    static QString display(const QStringList &keys);

private:
    static QString join(const QStringList &keys) { return keys.join(QChar(0x1f)); }
    const Binding *exact(const QStringList &keys) const;
    bool hasLonger(const QStringList &keys) const;

    QMap<QString, Binding> m_bindings;
    QStringList m_pending;
    int m_count = 0;
};
