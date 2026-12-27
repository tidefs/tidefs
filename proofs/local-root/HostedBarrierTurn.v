(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* One Pool issues a bounded stage at a time. Provider execution checks
   predecessor, exact writes, barrier, readback and required postconditions.
   Success authorizes only the named successor turn. *)
Inductive Step := Body | Inventory | First | Second | Settled | Fenced.
Record Evidence := Completed { prior : bool; exact : bool; barrier : bool;
                               readback : bool; mates : bool }.
Definition complete e := prior e && exact e && barrier e && readback e && mates e.
Definition advance s e := if complete e then
   match s with Body => Inventory | Inventory => First | First => Second
              | Second => Settled | _ => s end
   else Fenced.
Definition run a b c := advance (advance (advance Inventory a) b) c.
Theorem no_failed_successor s e : complete e = false -> advance s e = Fenced.
Proof. unfold advance. intros H. now rewrite H. Qed.
Theorem no_failed_selection a b c : run a b c = Settled ->
  complete a = true /\ complete b = true /\ complete c = true.
Proof. unfold run, advance. destruct (complete a), (complete b), (complete c);
  try discriminate; auto. Qed.
Theorem verified_reads e : complete e = true -> readback e = true /\ mates e = true.
Proof. unfold complete. repeat rewrite andb_true_iff. intuition. Qed.
Theorem no_reissue e : advance Fenced e = Fenced.
Proof. unfold advance. destruct (complete e); reflexivity. Qed.
Print Assumptions no_failed_selection.
Print Assumptions verified_reads.
