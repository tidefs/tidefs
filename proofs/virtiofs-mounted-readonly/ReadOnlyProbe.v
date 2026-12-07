(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool ZArith Strings.String.
From TideGuest Require Import AccessProbe.
Import ListNotations.
(* Existing regular file "other", unused destination "absent". These are
   guest syscall observations, not a model of VFS or wire dispatch. *)
Inductive attempt := WriteOpen | Truncate | Create | Rename | Unlink.
Definition attempts := [WriteOpen;Truncate;Create;Rename;Unlink].
Definition denied (r:Z*Z) := matches ReadOnly (fst r) (snd r).
Definition passes observe := forallb (fun a=>denied (observe a)) attempts.
Lemma covered a : In a attempts. Proof. destruct a;unfold attempts;cbn;tauto. Qed.
Theorem refused_exact r : denied r=true <-> r=((-1)%Z,30%Z).
Proof. destruct r as [rc err];unfold denied;cbn [fst snd];rewrite error_exact by discriminate;cbn [errno];split;[intros [-> ->]|intro E;inversion E];auto. Qed.
Theorem every_attempt_required observe : passes observe=true <-> forall a, observe a=((-1)%Z,30%Z).
Proof. unfold passes;rewrite forallb_forall;split;intros H a;[apply refused_exact,H,covered|intro;apply refused_exact,H]. Qed.
Theorem order_distinct : NoDup attempts.
Proof. unfold attempts;repeat constructor;cbn;intuition discriminate. Qed.
Open Scope string_scope.
Definition c_op a := match a with WriteOpen=>"WRITE_OPEN" | Truncate=>"TRUNCATE_FILE" | Create=>"CREATE_FILE" | Rename=>"RENAME_FILE" | Unlink=>"UNLINK_FILE" end.
Redirect "probe-ro-attempts" Eval vm_compute in ("{ "++String.concat ", " (List.map c_op attempts)++" }").
(* Use the same checked failure predicate as access(2), with EROFS fixed. *)
Redirect "probe-ro-refused" Eval vm_compute in (c_pred ReadOnly).
