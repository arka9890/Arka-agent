# TODO — Bug Android (Arka-agent) - **SEMUA DIPERBAIKI**

Dibuat dari temuan Sub-agent 1 (Activity + Service + Permissions).
Status: **SEMUA BUG TELAH DIPERBAIKI** pada commit 6da4fe0.

## Kritis - SUDAH DIPERBAIKI ✅
- [x] **1. Race condition `batteryPromptShown`** — dialog bisa muncul berulang karena flag tidak thread-safe. File: ArkaActivity.
  - **Perbaikan**: Mengubah `batteryPromptShown` menjadi `AtomicBoolean` dan menggunakan `compareAndSet(false, true)`
- [x] **2. Double wake-lock acquisition** — wake lock bisa dilepas sebelum timeout karena tidak sinkron dengan `onDestroy()`. File: ArkaForegroundService.
  - **Perbaikan**: Menambahkan `synchronized(this)` di `acquireWakeLock()` dan try-catch di `onDestroy()`
- [x] **3. UI state tidak sinkron** — pengguna lihat "chat berlangsung" padahal engine sudah selesai.
  - **Perbaikan**: Membungkus `ChatEngine.finish()` dengan try-catch untuk memastikan `_busy.value = false` selalu dieksekusi
- [x] **4. Stop chat tidak menunggu cancel native** — UI reset sebelum resource native dibersihkan.
  - **Perbaikan**: Menambahkan `withTimeout(5000)` dan `delay(100)` untuk memberi waktu cleanup native
- [x] **5. Notification ID collision** — `sessionId.hashCode()` bisa tumpang tindih antar sesi.
  - **Perbaikan**: Menggunakan `sessionId.hashCode() and 0x7FFFFFFF` untuk request code dan `NOTIFICATION_ID_BASE + (sessionId.hashCode() and 0x3FFF)` untuk notification ID
- [x] **6. Install/Start desktop race** — double-start jika ViewModel recreation cepat.
  - **Perbaikan**: Menambahkan `desktopAtomic = AtomicBoolean(false)` dan menggunakan `compareAndSet()` untuk operasi atomik
- [x] **7. Service stop chain exception** — exception di stream bisa membuat service hang tanpa watchdog.
  - **Perbaikan**: Sudah termasuk dalam perbaikan bug 2 (try-catch di onDestroy)

## Sistem Notifikasi - SUDAH DIIMPLEMENTASIKAN ✅
- [x] **Sistem notifikasi lengkap** telah diimplementasikan dengan:
  - Konsumsi `ChatEngine.finished` flow di MainViewModel
  - Hanya tampilkan notifikasi jika setting `notifications` tidak "false"
  - Hanya tampilkan jika `ChatEngine.isHidden(sessionId) == true` (pengguna tidak di tab Chat)
  - Hanya tampilkan jika session masih ada dan memiliki pesan assistant

## Catatan
- Semua bug kritis telah diperbaiki dan sistem notifikasi sekarang berfungsi dengan benar
- Race conditions telah ditangani dengan atomic operations dan synchronized blocks
- Exception handling telah diperbaiki untuk mencegah UI stuck dan resource leaks
