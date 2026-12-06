(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require DirectoryStream.
Local Open Scope string_scope.
(* Enumerate BEFORE skipping. A resumed page must not restart its cookies at 1. *)
Definition suffix := DirectoryStream.suffix_with
 (fun rows=>rows++".enumerate().map(|(i, row)| ((i + 1) as i64, row))")
 (fun k rows=>rows++".skip("++k++")") "rows" "start".
Set Printing Width 2000.
Redirect "directory-suffix" Eval vm_compute in suffix.

(* The reply builder rejected the current row without appending it. *)
Definition stop_reply emitted := match DirectoryStream.blocked emitted with
| DirectoryStream.Send=>"r.ok()" | DirectoryStream.BadBuffer=>"r.error(libc::EINVAL)" end.
Definition full_reply := "if emitted { " ++ stop_reply true ++ " } else { " ++ stop_reply false ++ " }".
Redirect "directory-full" Eval vm_compute in full_reply.
