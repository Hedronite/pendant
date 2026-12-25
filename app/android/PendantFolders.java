package com.hedronite.pendant;

import android.app.Activity;
import android.app.Fragment;
import android.app.FragmentManager;
import android.content.ContentResolver;
import android.content.Context;
import android.content.Intent;
import android.content.UriPermission;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.provider.DocumentsContract;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.lang.reflect.Field;
import java.nio.charset.StandardCharsets;
import java.util.HashSet;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

public final class PendantFolders {
    /** The error of the last failed call. 0: none. */
    public static volatile int lastError;

    public static final int ERROR_CANCELLED = 1;
    public static final int ERROR_NO_ACTIVITY = -2;
    public static final int ERROR_INTERRUPTED = -3;
    public static final int ERROR_PROVIDER = -4;
    public static final int ERROR_NOT_KEPT = -5;
    public static final int ERROR_READ_ONLY = -6;
    public static final int ERROR_EXISTS = -7;
    public static final int ERROR_INVALID_NAME = -8;

    private static final int REQUEST = 0x0D1;
    private static final String TAG = "pendant-d1-picker";
    private static final String TMP_PREFIX = ".pendant-sync-";
    private static final String TMP_SUFFIX = ".tmp";
    private static final int COPY_BUF = 16384;

    private PendantFolders() {}

    /**
     * Shows the tree picker and returns the picked tree's URI, persisting
     * read+write permission when granted or falling back to read-only.
     */
    public static String pick(int timeoutSeconds) {
        lastError = 0;
        final Activity activity = resumedActivity();
        if (activity == null) {
            lastError = ERROR_NO_ACTIVITY;
            return null;
        }
        final Request request = new Request();
        Picker.pending = request;
        activity.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                FragmentManager fragments = activity.getFragmentManager();
                fragments.beginTransaction().add(new Picker(), TAG).commitAllowingStateLoss();
            }
        });
        try {
            if (!request.done.await(timeoutSeconds, TimeUnit.SECONDS)) {
                lastError = ERROR_INTERRUPTED;
                return null;
            }
        } catch (InterruptedException e) {
            lastError = ERROR_INTERRUPTED;
            return null;
        }
        if (request.tree == null) {
            lastError = request.error != 0 ? request.error : ERROR_CANCELLED;
            return null;
        }
        ContentResolver resolver = activity.getContentResolver();
        try {
            resolver.takePersistableUriPermission(
                    request.tree,
                    Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
        } catch (SecurityException writeDenied) {
            try {
                resolver.takePersistableUriPermission(
                        request.tree, Intent.FLAG_GRANT_READ_URI_PERMISSION);
            } catch (SecurityException readDenied) {
                lastError = ERROR_PROVIDER;
                return null;
            }
        }
        return request.tree.toString();
    }

    /** Whether a read permission on tree is still persisted for the app. */
    public static boolean kept(String tree) {
        lastError = 0;
        Context context = application();
        if (context == null) {
            lastError = ERROR_NO_ACTIVITY;
            return false;
        }
        Uri uri = Uri.parse(tree);
        for (UriPermission permission : context.getContentResolver().getPersistedUriPermissions()) {
            if (permission.getUri().equals(uri) && permission.isReadPermission()) {
                return true;
            }
        }
        lastError = ERROR_NOT_KEPT;
        return false;
    }

    /** Whether a write permission on tree is still persisted for the app. */
    public static boolean isWritable(String tree) {
        lastError = 0;
        Context context = application();
        if (context == null) {
            lastError = ERROR_NO_ACTIVITY;
            return false;
        }
        Uri uri = Uri.parse(tree);
        for (UriPermission permission : context.getContentResolver().getPersistedUriPermissions()) {
            if (permission.getUri().equals(uri) && permission.isWritePermission()) {
                return true;
            }
        }
        return false;
    }

    /** Counts the tree: "mdTop,mdTotal,otherFiles,folders", or null on error. */
    public static String count(String tree) {
        lastError = 0;
        Context context = application();
        if (context == null) {
            lastError = ERROR_NO_ACTIVITY;
            return null;
        }
        try {
            Uri uri = Uri.parse(tree);
            int[] counts = new int[4];
            walkCount(context.getContentResolver(), uri, DocumentsContract.getTreeDocumentId(uri), true, counts);
            return counts[0] + "," + counts[1] + "," + counts[2] + "," + counts[3];
        } catch (Exception e) {
            lastError = ERROR_PROVIDER;
            return null;
        }
    }

    /**
     * Delta-mirrors Markdown files from tree into mirrorDir:
     * skips hidden entries and non-.md files, validates every display name,
     * copies changed/new files atomically, and prunes deleted files and empty dirs.
     * Returns "copied,skipped,pruned", or null with lastError set.
     */
    public static String syncMirror(String tree, String mirrorDir) {
        lastError = 0;
        Context context = application();
        if (context == null) {
            lastError = ERROR_NO_ACTIVITY;
            return null;
        }
        if (mirrorDir == null || mirrorDir.isEmpty()) {
            lastError = ERROR_INVALID_NAME;
            return null;
        }
        File root = new File(mirrorDir);
        if (!root.exists() && !root.mkdirs()) {
            lastError = ERROR_PROVIDER;
            return null;
        }
        try {
            Uri uri = Uri.parse(tree);
            int[] stats = new int[3]; // copied, skipped, pruned
            Set<String> seen = new HashSet<String>();
            walkSync(context.getContentResolver(), uri, DocumentsContract.getTreeDocumentId(uri), "", root, seen, stats);
            pruneMirror(root, "", seen, stats);
            return stats[0] + "," + stats[1] + "," + stats[2];
        } catch (IllegalArgumentException e) {
            lastError = ERROR_INVALID_NAME;
            return null;
        } catch (Exception e) {
            lastError = ERROR_PROVIDER;
            return null;
        }
    }

    /**
     * Creates a new Markdown note inside inboxRelDir under tree without overwriting.
     * Refuses with ERROR_READ_ONLY or ERROR_EXISTS if not writable or already present.
     */
    public static boolean writeCapture(String tree, String inboxRelDir, String filename, String utf8Text) {
        lastError = 0;
        Context context = application();
        if (context == null) {
            lastError = ERROR_NO_ACTIVITY;
            return false;
        }
        if (!isWritable(tree)) {
            lastError = ERROR_READ_ONLY;
            return false;
        }
        if (!isSafeName(filename) || !isMarkdown(filename) || inboxRelDir == null || inboxRelDir.isEmpty()) {
            lastError = ERROR_INVALID_NAME;
            return false;
        }
        String[] segments = inboxRelDir.split("/", -1);
        for (String seg : segments) {
            if (!isSafeName(seg)) {
                lastError = ERROR_INVALID_NAME;
                return false;
            }
        }
        try {
            ContentResolver resolver = context.getContentResolver();
            Uri treeUri = Uri.parse(tree);
            String parentId = DocumentsContract.getTreeDocumentId(treeUri);
            for (String seg : segments) {
                String existingDir = findChildId(resolver, treeUri, parentId, seg, true);
                if (existingDir != null) {
                    parentId = existingDir;
                } else {
                    Uri parentUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, parentId);
                    Uri createdDir = DocumentsContract.createDocument(
                            resolver, parentUri, DocumentsContract.Document.MIME_TYPE_DIR, seg);
                    if (createdDir == null) {
                        lastError = ERROR_PROVIDER;
                        return false;
                    }
                    parentId = DocumentsContract.getDocumentId(createdDir);
                }
            }
            if (findChildId(resolver, treeUri, parentId, filename, false) != null) {
                lastError = ERROR_EXISTS;
                return false;
            }
            Uri parentUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, parentId);
            Uri docUri = DocumentsContract.createDocument(resolver, parentUri, "text/markdown", filename);
            if (docUri == null) {
                lastError = ERROR_PROVIDER;
                return false;
            }
            OutputStream out = resolver.openOutputStream(docUri, "w");
            if (out == null) {
                lastError = ERROR_PROVIDER;
                return false;
            }
            try {
                out.write(utf8Text.getBytes(StandardCharsets.UTF_8));
                out.flush();
            } finally {
                out.close();
            }
            return true;
        } catch (SecurityException e) {
            lastError = ERROR_READ_ONLY;
            return false;
        } catch (Exception e) {
            lastError = ERROR_PROVIDER;
            return false;
        }
    }

    private static boolean isMarkdown(String name) {
        return name.toLowerCase(Locale.ROOT).endsWith(".md");
    }

    private static boolean isSafeName(String name) {
        if (name == null || name.isEmpty() || ".".equals(name) || "..".equals(name)) {
            return false;
        }
        if (name.startsWith(".")) {
            return false;
        }
        return name.indexOf('/') < 0 && name.indexOf('\\') < 0 && name.indexOf('\0') < 0;
    }

    private static void walkCount(ContentResolver resolver, Uri tree, String parent, boolean top, int[] counts) {
        Uri children = DocumentsContract.buildChildDocumentsUriUsingTree(tree, parent);
        String[] columns = {
            DocumentsContract.Document.COLUMN_DOCUMENT_ID,
            DocumentsContract.Document.COLUMN_DISPLAY_NAME,
            DocumentsContract.Document.COLUMN_MIME_TYPE,
        };
        Cursor cursor = resolver.query(children, columns, null, null, null);
        if (cursor == null) {
            return;
        }
        try {
            while (cursor.moveToNext()) {
                String id = cursor.getString(0);
                String name = cursor.getString(1);
                String mime = cursor.getString(2);
                if (name == null || name.startsWith(".")) {
                    continue;
                }
                if (DocumentsContract.Document.MIME_TYPE_DIR.equals(mime)) {
                    counts[3]++;
                    walkCount(resolver, tree, id, false, counts);
                } else if (isMarkdown(name)) {
                    counts[1]++;
                    if (top) {
                        counts[0]++;
                    }
                } else {
                    counts[2]++;
                }
            }
        } finally {
            cursor.close();
        }
    }

    private static void walkSync(
            ContentResolver resolver,
            Uri tree,
            String parent,
            String relPrefix,
            File mirrorRoot,
            Set<String> seen,
            int[] stats) throws Exception {
        Uri children = DocumentsContract.buildChildDocumentsUriUsingTree(tree, parent);
        String[] columns = {
            DocumentsContract.Document.COLUMN_DOCUMENT_ID,
            DocumentsContract.Document.COLUMN_DISPLAY_NAME,
            DocumentsContract.Document.COLUMN_MIME_TYPE,
            DocumentsContract.Document.COLUMN_SIZE,
            DocumentsContract.Document.COLUMN_LAST_MODIFIED,
        };
        Cursor cursor = resolver.query(children, columns, null, null, null);
        if (cursor == null) {
            return;
        }
        try {
            while (cursor.moveToNext()) {
                String id = cursor.getString(0);
                String name = cursor.getString(1);
                String mime = cursor.getString(2);
                long size = cursor.isNull(3) ? -1L : cursor.getLong(3);
                long mtime = cursor.isNull(4) ? 0L : cursor.getLong(4);
                if (name == null || name.startsWith(".")) {
                    continue;
                }
                if (!isSafeName(name)) {
                    throw new IllegalArgumentException("unsafe display name");
                }
                String rel = relPrefix.isEmpty() ? name : relPrefix + "/" + name;
                if (DocumentsContract.Document.MIME_TYPE_DIR.equals(mime)) {
                    walkSync(resolver, tree, id, rel, mirrorRoot, seen, stats);
                } else if (isMarkdown(name)) {
                    seen.add(rel);
                    File target = new File(mirrorRoot, rel);
                    if (target.isFile() && size >= 0 && target.length() == size && mtime > 0 && target.lastModified() == mtime) {
                        stats[1]++;
                        continue;
                    }
                    copyAtomic(resolver, tree, id, target, mtime);
                    stats[0]++;
                }
            }
        } finally {
            cursor.close();
        }
    }

    private static void copyAtomic(ContentResolver resolver, Uri tree, String docId, File target, long mtime) throws Exception {
        File parent = target.getParentFile();
        if (parent != null && !parent.exists() && !parent.mkdirs()) {
            throw new IllegalStateException("mkdir failed");
        }
        Uri docUri = DocumentsContract.buildDocumentUriUsingTree(tree, docId);
        File tmp = new File(parent, TMP_PREFIX + System.nanoTime() + TMP_SUFFIX);
        InputStream in = resolver.openInputStream(docUri);
        if (in == null) {
            throw new IllegalStateException("openInputStream returned null");
        }
        try {
            FileOutputStream out = new FileOutputStream(tmp);
            try {
                byte[] buf = new byte[COPY_BUF];
                int n;
                while ((n = in.read(buf)) >= 0) {
                    if (n > 0) {
                        out.write(buf, 0, n);
                    }
                }
                out.getFD().sync();
            } finally {
                out.close();
            }
        } finally {
            in.close();
        }
        if (!tmp.renameTo(target)) {
            if (target.exists() && !target.delete()) {
                tmp.delete();
                throw new IllegalStateException("replace target failed");
            }
            if (!tmp.renameTo(target)) {
                tmp.delete();
                throw new IllegalStateException("rename temp failed");
            }
        }
        if (mtime > 0) {
            target.setLastModified(mtime);
        }
    }

    private static void pruneMirror(File dir, String relPrefix, Set<String> seen, int[] stats) {
        File[] children = dir.listFiles();
        if (children == null) {
            return;
        }
        for (File child : children) {
            String name = child.getName();
            String rel = relPrefix.isEmpty() ? name : relPrefix + "/" + name;
            if (child.isDirectory()) {
                pruneMirror(child, rel, seen, stats);
                File[] remaining = child.listFiles();
                if (remaining == null || remaining.length == 0) {
                    child.delete();
                }
            } else if (name.startsWith(TMP_PREFIX) && name.endsWith(TMP_SUFFIX)) {
                child.delete();
            } else if (!seen.contains(rel)) {
                if (child.delete()) {
                    stats[2]++;
                }
            }
        }
    }

    private static String findChildId(ContentResolver resolver, Uri tree, String parentId, String targetName, boolean wantDir) {
        Uri children = DocumentsContract.buildChildDocumentsUriUsingTree(tree, parentId);
        String[] columns = {
            DocumentsContract.Document.COLUMN_DOCUMENT_ID,
            DocumentsContract.Document.COLUMN_DISPLAY_NAME,
            DocumentsContract.Document.COLUMN_MIME_TYPE,
        };
        Cursor cursor = resolver.query(children, columns, null, null, null);
        if (cursor == null) {
            return null;
        }
        try {
            while (cursor.moveToNext()) {
                String id = cursor.getString(0);
                String name = cursor.getString(1);
                String mime = cursor.getString(2);
                if (name == null) {
                    continue;
                }
                boolean isDir = DocumentsContract.Document.MIME_TYPE_DIR.equals(mime);
                if (targetName.equalsIgnoreCase(name) && isDir == wantDir) {
                    return id;
                }
            }
        } finally {
            cursor.close();
        }
        return null;
    }

    private static Context application() {
        try {
            return (Context) Class.forName("android.app.ActivityThread")
                    .getMethod("currentApplication")
                    .invoke(null);
        } catch (Exception e) {
            return null;
        }
    }

    private static Activity resumedActivity() {
        try {
            Class<?> threadClass = Class.forName("android.app.ActivityThread");
            Object thread = threadClass.getMethod("currentActivityThread").invoke(null);
            Field activities = threadClass.getDeclaredField("mActivities");
            activities.setAccessible(true);
            for (Object record : ((Map<?, ?>) activities.get(thread)).values()) {
                Class<?> recordClass = record.getClass();
                Field paused = recordClass.getDeclaredField("paused");
                paused.setAccessible(true);
                if (!paused.getBoolean(record)) {
                    Field activity = recordClass.getDeclaredField("activity");
                    activity.setAccessible(true);
                    return (Activity) activity.get(record);
                }
            }
        } catch (Exception e) {
            return null;
        }
        return null;
    }

    private static final class Request {
        final CountDownLatch done = new CountDownLatch(1);
        volatile Uri tree;
        volatile int error;
    }

    /** Starts the picker and takes its result; removes itself after. */
    @SuppressWarnings("deprecation")
    public static final class Picker extends Fragment {
        static volatile Request pending;

        public Picker() {}

        @Override
        public void onCreate(Bundle state) {
            super.onCreate(state);
            Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
            intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
                    | Intent.FLAG_GRANT_WRITE_URI_PERMISSION
                    | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
            try {
                startActivityForResult(intent, REQUEST);
            } catch (Exception e) {
                finish(null, ERROR_PROVIDER);
            }
        }

        @Override
        public void onActivityResult(int request, int result, Intent data) {
            if (request != REQUEST) {
                return;
            }
            Uri tree = (result == Activity.RESULT_OK && data != null) ? data.getData() : null;
            finish(tree, tree == null ? ERROR_CANCELLED : 0);
        }

        private void finish(Uri tree, int error) {
            Request current = pending;
            pending = null;
            if (current != null) {
                current.tree = tree;
                current.error = error;
                current.done.countDown();
            }
            if (getFragmentManager() != null) {
                getFragmentManager().beginTransaction().remove(this).commitAllowingStateLoss();
            }
        }
    }
}
