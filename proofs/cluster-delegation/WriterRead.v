(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import Holder Reservations CachePublish CommittedWrite.
Import ListNotations.
(* A locally refused call has no holder event. After local admission, a
   successful Begin consumes the fresh use ID even if the read is cancelled.
   The local voter uses Read, the writer RPC uses Write. Both count on a
   writer grant. Local scope, profile, operand and transport checks are abstract. *)
Definition writer_call (ready:bool) op g id := if ready then [Begin g op id] else [].
Theorem refused_calls_preserve_writer h op g ids :
 run (flat_map (writer_call false op g) ids) h=h.
Proof. induction ids; simpl; auto. Qed.
Theorem cancelled_admitted_read_spends_writer floor g id op : floor<g -> 0<id ->
 let t := Grant g Write in let fresh := Holder floor (Some (Slot t 0 [])) in
 run (writer_call true op g id ++ [EndUse g id]) fresh=Holder floor (Some (Slot t id [])).
Proof. intros F I. set (t:=Grant g Write).
 change (end_use (step (Holder floor (Some (Slot t 0 []))) (Begin g op id)) g id = Holder floor (Some (Slot t id []))).
 assert (B:begin_use (Holder floor (Some (Slot t 0 []))) g op id =
   Some (Holder floor (Some (Slot t id [id])))).
 { apply Nat.ltb_lt in F,I. cbn [t begin_use ticket right high serial resident pins stopped permits].
   destruct op; now rewrite Nat.eqb_refl,F,I. }
 cbn [step]; rewrite B. cbn [end_use resident ticket serial t pins high stopped].
 rewrite Nat.eqb_refl. cbn [remove]. destruct (Nat.eq_dec id id); [|congruence].
 change ((if g <=? floor then Holder floor None else Holder floor (Some (Slot t id []))) = Holder floor (Some (Slot t id []))).
 assert ((g <=? floor)=false) as L by (apply Nat.leb_gt; lia).
 now rewrite L. Qed.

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
(* Both voters interpret a committed root through the same abstract byte map.
   Changing the route does not change the root from the writer's receipt. *)
Theorem survivor_read_before_next_write old live w g expected prior current bytes payload :
 stage old w g expected prior bytes=Some payload -> writer_open live w g=true ->
 stage live w g expected current bytes=
   if prior =? current then Some payload else None.
Proof. intros S O. apply writer_read_exact_root in S as (_ & -> & ->).
 unfold stage; rewrite O. simpl. destruct (Nat.eqb_spec prior current); subst; reflexivity. Qed.
Theorem closing_writer_stages_nothing b w g x y bytes : stage (start_recall b w g) w g x y bytes=None.
Proof. unfold stage. now rewrite marked_closed. Qed.
Theorem recalled_writer_drops_staged_bytes h recalled g pin es staged : g<=recalled ->
 deliver (run es (recall h recalled)) g pin staged=None.
Proof. intros L. pose proof (floor_history (recall h recalled) es) as F. unfold recall at 1 in F. rewrite settled_floor in F.
 unfold deliver. destruct (Nat.ltb_spec (stopped (run es (recall h recalled))) g); [lia|reflexivity]. Qed.
