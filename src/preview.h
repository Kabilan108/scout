#pragma once

#include <QImage>
#include <QMovie>
#include <QPlainTextEdit>
#include <QPointer>
#include <QProcess>
#include <QStackedWidget>
#include <QTimer>

#include <KSyntaxHighlighting/Repository>

#include <functional>
#include <optional>
#include <vector>

#include "columnview.h"
#include "dirmodel.h"

namespace KSyntaxHighlighting {
class SyntaxHighlighter;
}

namespace preview {
// Runs on the loading thread before each image preview is read. Tests slow loads down with it.
using LoadHook = void (*)(const QString &path);
void setLoadHook(LoadHook hook);
} // namespace preview

// The image previews being loaded: of the file under the cursor, and of files it passed.
//
// With j held down the cursor is on a file for less time than a photo takes to
// load. Dropping each load for the next would show nothing until the key goes
// up. So a load that has begun is finished and shown, and the next one kept is
// that of the file the cursor is on by then: pictures follow a little behind the
// cursor. The file under the cursor always loads beside those. A load can't be
// stopped once it has begun, so one given up runs on, but nothing it finds shows.
class ImageLoads {
public:
    struct Load {
        quint64 id = 0;
        FileEntry entry;
        QString caption;
        QSize target;
        qint64 begunAt = 0; // ms
        bool begun = false;
    };
    enum class Arrived { Nothing, Wanted, Passed };

    // A passed load that takes longer lets another one load beside it.
    static constexpr qint64 kPatience = 300;
    // When both take long, the older one is given up after this. A photo is done by then.
    static constexpr qint64 kEnough = 1000;
    static constexpr int kPassed = 2;
    // Loads that run at once, given up or not, unless the wanted one has waited too long.
    static constexpr int kRunning = kPassed + 1;

    ImageLoads(std::function<void(const Load &)> begin, std::function<qint64()> clock);

    bool isWanted(const QString &path) const { return m_wanted && m_wanted->entry.path == path; }
    const Load *wanted() const { return m_wanted ? &*m_wanted : nullptr; }
    // The files whose pictures are still to show, oldest first.
    QStringList kept() const;
    int running() const { return int(m_running.size()); }

    // Loads the file under the cursor. The load before it is passed on, or given up.
    void start(Load load);
    // The cursor came back to a file it passed that still loads: that load is wanted again, the others given up.
    bool comeBack(const QString &path);
    void stopPassed();
    void stop();
    // A load that began has ended. Fills in `load` when its picture is to show.
    Arrived ended(quint64 id, Load *load);
    // Begins the wanted load now if it still waits for others, which may hang, as on a dead network mount. Those
    // given up are forgotten: they end whenever they can.
    void hurry();

private:
    void pass();
    void beginWaiting();
    void begin(Load &load);

    std::function<void(const Load &)> m_begin;
    std::function<qint64()> m_clock;
    std::optional<Load> m_wanted;
    std::vector<Load> m_passed; // oldest first, each begun
    QSet<quint64> m_running; // begun and not ended, given up or not
    quint64 m_lastId = 0;
};

class ImageView : public QWidget {
    Q_OBJECT
public:
    using QWidget::QWidget;
    void setImage(const QImage &image, const QString &path, const QString &caption);
    void setFrame(const QImage &image);
    void setCaption(const QString &caption);
    void clear();
    QString path() const { return m_path; }
    bool hasImage() const { return !m_image.isNull(); }
    QImage image() const { return m_image; }
    QString caption() const { return m_caption; }

protected:
    void paintEvent(QPaintEvent *event) override;
    void mousePressEvent(QMouseEvent *event) override;
    void mouseMoveEvent(QMouseEvent *event) override;

private:
    QImage m_image;
    QString m_path;
    QString m_caption;
    QPoint m_pressPos;
    bool m_pressed = false;
};

// Read-only text with an optional line-number gutter on the left.
class CodeView : public QPlainTextEdit {
    Q_OBJECT
public:
    explicit CodeView(QWidget *parent = nullptr);
    void setLineNumbers(bool on);
    bool lineNumbers() const { return m_lineNumbers; }
    int gutterWidth() const;
    void paintGutter(QPaintEvent *event);

protected:
    void resizeEvent(QResizeEvent *event) override;
    void changeEvent(QEvent *event) override;

private:
    void updateMargins();

    QWidget *m_gutter;
    bool m_lineNumbers = false;
};

class InfoView : public QWidget {
    Q_OBJECT
public:
    using QWidget::QWidget;
    void setEntry(const FileEntry &entry, const QString &mimeDescription, const QString &note = {});

protected:
    void paintEvent(QPaintEvent *event) override;

private:
    FileEntry m_entry;
    QString m_mime;
    QString m_note;
};

class Preview : public QStackedWidget {
    Q_OBJECT
public:
    enum class Kind { None, Directory, Text, Image, Info };

    Preview(Marks *marks, QWidget *parent = nullptr);
    ~Preview() override;

    void showEntry(const FileEntry &entry);
    void clear();
    // Gives up the pictures still loading. What is shown stays.
    void stopImageLoads();
    void setOptions(const ViewOptions &options);
    // Line numbers for text files; never for hex dumps or archive listings.
    void setLineNumbers(bool on);
    bool lineNumbersShown() const { return m_text->lineNumbers(); }
    bool lineNumbersEnabled() const { return m_lineNumbers; }
    void applyTheme();

    Kind kind() const { return m_kind; }
    QString path() const { return m_path; }
    QString text() const;
    bool imageShown() const { return m_kind == Kind::Image && m_image->hasImage(); }
    ImageView *imageView() const { return m_image; }
    bool isAnimating() const { return m_movie && m_movie->state() == QMovie::Running; }
    // Moves a PDF preview `delta` pages, stopping at the first and last page.
    // False when the preview isn't a PDF with a known page count.
    bool turnPage(int delta);
    int pdfPage() const { return m_pdfPage; }
    int pdfPages() const { return m_pdfPages; }
    ColumnView *dirView() const { return m_dirView; }
    DirModel *dirModel() const { return m_dirModel; }
    // Name to select when the previewed directory finishes loading.
    void setDirCursorHint(const QString &name) { m_dirCursorHint = name; }

protected:
    void showEvent(QShowEvent *event) override;
    void hideEvent(QHideEvent *event) override;

private:
    void stopBackgroundWork();
    void showFile(const FileEntry &entry);
    void showText(const QString &text, const QString &path, bool highlight);
    void replaceText(const QString &text, const KSyntaxHighlighting::Definition &def);
    void showImageAsync(const FileEntry &entry);
    void beginImageLoad(const ImageLoads::Load &load);
    void imageArrived(quint64 id, const QImage &image, QSize original, int frames, const QString &error);
    void showWaiting();
    void showArchiveAsync(const FileEntry &entry);
    void showProcessImage(const FileEntry &entry, const QString &program, const QStringList &args);
    void startAnimation(const QString &path, QSize scaledSize);
    void showPdf(const FileEntry &entry);
    void renderPdfPage();
    QString pdfCaption() const;
    void showInfo(const FileEntry &entry, const QString &note = {});
    QSize imageTargetSize() const;

    DirModel *m_dirModel;
    ColumnView *m_dirView;
    CodeView *m_text;
    ImageView *m_image;
    InfoView *m_info;
    KSyntaxHighlighting::Repository m_repo;
    KSyntaxHighlighting::SyntaxHighlighter *m_highlighter;
    QPointer<QProcess> m_process;
    QPointer<QProcess> m_infoProcess;
    QPointer<QMovie> m_movie;
    FileEntry m_pdf;
    int m_pdfPage = 0;
    int m_pdfPages = 0;
    Kind m_kind = Kind::None;
    bool m_lineNumbers = true;
    bool m_textFile = false; // the text page shows a file's text, not a hex dump or listing
    QString m_path;
    QString m_dirCursorHint;
    quint64 m_generation = 0;
    ImageLoads m_loads;
    // Once the file under the cursor has taken this long, its name replaces the last picture.
    QTimer m_slow;
};
