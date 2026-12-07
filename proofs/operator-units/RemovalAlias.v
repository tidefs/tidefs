(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.

Inductive scope := Pool | Filesystem | Volume | Device | Snapshot | Clone | Bookmark.
Inductive verb := Destroy | Remove | Delete | Rm.
Definition canonical s := match s with
  | Device => Remove | Clone | Bookmark => Delete | _ => Destroy end.
Definition normalize s v := match v with Rm => canonical s | _ => v end.

(* The parsed operands and every subsequent authority decision are shared. *)
Theorem rm_preserves_dispatch : forall (A B : Type) (run : scope -> verb -> list A -> B) s args,
  run s (normalize s Rm) args = run s (canonical s) args.
Proof. reflexivity. Qed.
