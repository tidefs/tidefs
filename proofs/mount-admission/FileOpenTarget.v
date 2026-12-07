(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* OPEN on a resolved inode; OPENDIR has a separate handle table. This
   models target admission, not lookup, allocation failures or durability. *)
Inductive operation := OpenFile (directory_only truncate : bool) | OpenDir.
Inductive outcome := FileOpened | DirectoryOpened | IsDirectory | NotDirectory.
Record state := State { size : nat; files : nat; directories : nat }.
Definition open_target (is_directory : bool) (op : operation) (s : state) :=
  match op with
  | OpenFile only trunc =>
      if is_directory then (IsDirectory,s) else if only then (NotDirectory,s)
      else (FileOpened,State (if trunc then 0 else size s) (S (files s)) (directories s))
  | OpenDir => if is_directory then (DirectoryOpened,State (size s) (files s) (S (directories s)))
               else (NotDirectory,s)
  end.
Theorem refused_no_effect dir op before reason after : open_target dir op before=(reason,after) ->
  (reason=IsDirectory \/ reason=NotDirectory) -> after=before.
Proof. destruct dir,op as [only trunc|];simpl;try destruct only;intros E [R|R];subst;congruence. Qed.
Theorem regular_directory_only trunc s : open_target false (OpenFile true trunc) s=(NotDirectory,s).
Proof. reflexivity. Qed.
Theorem ordinary_truncate s : open_target false (OpenFile false true) s=
  (FileOpened,State 0 (S (files s)) (directories s)).
Proof. reflexivity. Qed.
Theorem directory_stream s : open_target true OpenDir s=
  (DirectoryOpened,State (size s) (files s) (S (directories s))).
Proof. reflexivity. Qed.
