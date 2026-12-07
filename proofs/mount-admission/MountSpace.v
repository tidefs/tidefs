(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith PeanoNat Lia.
(* Inputs use frame indices, not bytes. Two reserved label areas are outside
   [First,End); Next is the selected frontier. Limits and counts are for one
   mounted directory; a second hard link consumes a name but not an inode. *)
Inductive input := First | End | Next | InodeLimit | Inodes.
Inductive amount := Val (k:input) | Succ (x:amount) | Minus (x y:amount)
 | IfWriter (x:amount).
Inductive field := Blocks | Free | Available | Files | FilesFree.
Definition rule f := match f with
| Blocks => Minus (Val End) (Val First)
| Free => Minus (Val End) (Val Next)
| Available => IfWriter (Minus (Val End) (Val Next))
| Files => Succ (Val InodeLimit)
| FilesFree => Minus (Val InodeLimit) (Val Inodes) end.
Fixpoint eval (v:input->nat) (can_publish:bool) (x:amount) := match x with
| Val k=>v k | Succ y=>S (eval v can_publish y)
| Minus y z=>eval v can_publish y - eval v can_publish z
| IfWriter y=>if can_publish then eval v can_publish y else 0 end.
Definition report v w f := eval v w (rule f).
Theorem extent_partition v w: v First <= v Next <= v End ->
 report v w Blocks = (v Next-v First) + report v w Free.
Proof. unfold report; simpl; lia. Qed.
Theorem available_exact v w: report v w Available = if w then report v w Free else 0.
Proof. destruct w; reflexivity. Qed.
Theorem consume_frames v v' w: v Next <= v' Next <= v End -> v End=v' End ->
 report v w Free = (v' Next-v Next) + report v' w Free.
Proof. unfold report; simpl; lia. Qed.
Theorem files_partition v w: v Inodes<=v InodeLimit ->
 report v w Files = 1 + v Inodes + report v w FilesFree.
Proof. unfold report; simpl; lia. Qed.

(* Writing data and adding a hard link may consume frames without allocating
   an inode. Only adding a newly reachable inode consumes an inode slot. *)
Theorem inode_slot_delta a b w : a InodeLimit=b InodeLimit ->
 a Inodes <= b Inodes <= b InodeLimit ->
 report a w FilesFree = (b Inodes-a Inodes) + report b w FilesFree.
Proof. unfold report; simpl; lia. Qed.
