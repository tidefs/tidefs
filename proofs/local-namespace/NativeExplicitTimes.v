(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool ZArith.ZArith.

(* Linux resolves NOW, enforces permissions, and supplies ctime.
   None denotes an omitted field. Data abstracts all inode/namespace
   identity and selected content/placement that timestamps cannot edit. *)
Section TimestampPublication.
  Context {Data : Type}.
  Record inode := Inode { data : Data; atime : Z; mtime : Z; ctime : Z }.
  Definition update (old : inode) (new_at mt : option Z) (ct : Z) :=
    Inode (data old)
          (match new_at with Some value => value | None => atime old end)
          (match mt with Some value => value | None => mtime old end) ct.
  Definition visible (ack permitted exact : bool) (old next : inode) :=
    if ack && permitted && exact then next else old.
  Theorem preserve_data old new_at mt ct : data (update old new_at mt ct) = data old.
  Proof. reflexivity. Qed.
  Theorem omit_access old mt ct : atime (update old None mt ct) = atime old.
  Proof. reflexivity. Qed.
  Theorem omit_modify old new_at ct : mtime (update old new_at None ct) = mtime old.
  Proof. reflexivity. Qed.
  Theorem successor_is_exact old a m c :
    visible true true true old (update old (Some a) (Some m) c) =
    Inode (data old) a m c.
  Proof. reflexivity. Qed.
  Theorem unsealed_times old next allowed exact :
    visible false allowed exact old next = old.
  Proof. reflexivity. Qed.
  Theorem refuse_wrong_graph old next ack allowed :
    visible ack allowed false old next = old.
  Proof. destruct ack, allowed; reflexivity. Qed.
  Theorem refused_permission old next ack exact :
    visible ack false exact old next = old.
  Proof. destruct ack; reflexivity. Qed.
End TimestampPublication.

Print Assumptions preserve_data.
Print Assumptions omit_access.
Print Assumptions omit_modify.
Print Assumptions successor_is_exact.
Print Assumptions unsealed_times.
Print Assumptions refuse_wrong_graph.
Print Assumptions refused_permission.
