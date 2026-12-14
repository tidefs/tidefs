(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.
Section Repair.
Context {Record:Type}.
(* After graph verification: unused pair, sole surviving record, mirrored
   record, or two valid records left by an interrupted rotation. A pair with
   no valid witness besides an unused blank pair is rejected by recovery. *)
Inductive pair := Empty | Single (r:Record) | Mirror (r:Record) | Split (old next:Record).
Definition records p:= match p with Empty=>[] |Single r|Mirror r=>[r]|Split x y=>[x;y] end.
Definition restore p:= match p with Empty=>Some Empty|Single r|Mirror r=>Some(Mirror r)|Split _ _=>None end.
Definition run p q:=match restore p,restore q with Some x,Some y=>Some(x,y)|_,_=>None end.
Theorem copy_preserves p r : restore p=Some r -> records p=records r /\ restore r=Some r.
Proof. destruct p;cbn;intros H;inversion H;auto. Qed.
Theorem split_no_plan p x y : run p (Split x y)=None /\ run (Split x y) p=None.
Proof. destruct p;split;reflexivity. Qed.
Theorem replay p q x y : run p q=Some(x,y) -> run x y=Some(x,y) /\ run x q=Some(x,y).
Proof. destruct p,q;cbn;intros H;inversion H;auto. Qed.
(* Receipt: same ordered retained roots, both copies of each verified root
   agree, and each unused pair is still blank. No successor is published. *)
Definition accept same even odd := same && even && odd.
Theorem receipt_exact s e o : accept s e o=true <-> s=true /\ e=true /\ o=true.
Proof. destruct s,e,o;cbn;intuition congruence. Qed.
End Repair.

(* Only a successful destination write, sync, destination readback and source
   recheck acknowledges a copy. An unacknowledged attempt may have changed
   bytes. A final receipt requires a separate complete graph/pair readback. *)
Inductive copy_observation := CheckedCopy | UnconfirmedCopy (bytes_changed:bool).
Inductive repair_outcome := Incomplete (confirmed:nat) | Receipt (confirmed:nat).
Fixpoint observe (completed:nat) steps (final_verified:bool) :=
 match steps with
 | [] => if final_verified then Receipt completed else Incomplete completed
 | CheckedCopy::rest => observe (S completed) rest final_verified
 | UnconfirmedCopy _::_ => Incomplete completed
 end.
Theorem failure_counts_only_checked n k changed rest v :
 observe n (repeat CheckedCopy k ++ UnconfirmedCopy changed :: rest) v = Incomplete (n+k).
Proof. revert n;induction k;intro n;cbn;[now rewrite PeanoNat.Nat.add_0_r|];rewrite IHk,PeanoNat.Nat.add_succ_r;reflexivity. Qed.
Theorem final_check_not_a_copy n k :
 observe n (repeat CheckedCopy k) false = Incomplete (n+k) /\
 observe n (repeat CheckedCopy k) true = Receipt (n+k).
Proof. revert n;induction k;intro n;cbn;[now rewrite PeanoNat.Nat.add_0_r|];rewrite PeanoNat.Nat.add_succ_r;apply IHk. Qed.

(* Neither an admission refusal nor an incomplete repair has a final receipt. *)
Inductive repair_report := RepairReceipt (copies : nat) | JsonRefusal | TextRefusal.
Definition report_repair (json : bool) result :=
  match result with
  | Some (Receipt copies) => RepairReceipt copies
  | None | Some (Incomplete _) => if json then JsonRefusal else TextRefusal
  end.

Theorem json_repair_failure_has_no_receipt result :
  (forall copies, result <> Some (Receipt copies)) -> report_repair true result = JsonRefusal.
Proof.
  destruct result as [[confirmed|confirmed]|]; try reflexivity.
  intros H; exfalso; now apply (H confirmed).
Qed.

Print Assumptions json_repair_failure_has_no_receipt.

(* Delivery is distinct from repair. A failed sink leaves the observed
   outcome available for stderr, without changing the report's verdict. *)
Definition deliver_repair_report {outcome : Type} (observed : outcome)
    (completed written flushed : bool) :=
  if written && flushed then (completed, None) else (false, Some observed).

Theorem failed_repair_output_preserves_observed_outcome {outcome : Type}
    (observed : outcome) completed written flushed :
  written = false \/ flushed = false ->
  deliver_repair_report observed completed written flushed = (false, Some observed).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions failed_repair_output_preserves_observed_outcome.
