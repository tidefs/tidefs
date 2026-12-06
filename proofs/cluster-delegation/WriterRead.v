(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import Holder Reservations CachePublish CommittedWrite.
Import ListNotations.
(* Server stage is a snapshot after a successful barrier. The frame reader is
   represented by bytes indexed by the applied root. Local publication is a
   later event; a captured reply is immutable, not continued authority. *)
Definition stage (b:book) who g expected applied (bytes:nat->list nat) :=
 if writer_open b who g && (expected =? applied) then Some (bytes applied) else None.
Definition deliver h g pin (staged:option (list nat)) :=
 if stopped h <? g then match resident h with
 | Some s => match right (ticket s) with
   | Write => if (serial (ticket s) =? g) && existsb (Nat.eqb pin) (pins s) then staged else None
   | Read => None end
 | None => None end else None.
Theorem writer_read_exact_root b w g expected applied bytes payload :
 stage b w g expected applied bytes=Some payload -> writer_open b w g=true /\ expected=applied /\ payload=bytes expected.
Proof. unfold stage. destruct (_ && _) eqn:E; [|discriminate]. intros [= <-].
 apply andb_true_iff in E as [A B]. now apply Nat.eqb_eq in B as ->. Qed.
Theorem closing_writer_stages_nothing b w g x y bytes : stage (start_recall b w g) w g x y bytes=None.
Proof. unfold stage. now rewrite marked_closed. Qed.
Theorem recalled_writer_drops_staged_bytes h recalled g pin es staged : g<=recalled ->
 deliver (run es (recall h recalled)) g pin staged=None.
Proof. intros L. pose proof (floor_history (recall h recalled) es) as F. unfold recall at 1 in F. rewrite settled_floor in F.
 unfold deliver. destruct (Nat.ltb_spec (stopped (run es (recall h recalled))) g); [lia|reflexivity]. Qed.
