(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import TypedSemantics.
Require Import ReceiptRefinement ReceiptABI.
Require FileProducer FrameJoin.
Import ListNotations.

(* Memory byte zero goes to the least significant eight pins. Split a scalar
   into least-significant bytes, or take the raw digest in its array order. *)
Fixpoint le (n:nat) : bits (n*8) -> list (bits 8) := match n return bits (n*8) -> _ with
  | O => fun _ => [] | S k => fun v => let parts := @vect_split bool 8 (k*8) v in
      fst parts :: le k (snd parts) end.
Definition lanes := @vect_to_list bool 8.
Lemma le_length n v : List.length (le n v) = n.
Proof. revert v; induction n; intros; cbn [le List.length]; auto. Qed.
Lemma le_bits n v : flat_map lanes (le n v) = vect_to_list v.
Proof. revert v; induction n; intros v.
  - destruct v. reflexivity.
  - cbn [le flat_map]. rewrite IHn. unfold lanes. rewrite <- vect_to_list_app, vect_app_split. reflexivity.
Qed.
Definition get f s := match s with
  | SessionLE => le 8 (sid f) | OperationLE => le 8 (op f) | TicketLE => le 8 (ticket f)
  | HandleLE => le 8 (handle f) | DigestRaw => le 32 (digest f) end.
Definition wire_bytes f := encode (Bits.zeroes 8) (get f).
Theorem wire_exact f : flat_map lanes (wire_bytes f) = vect_to_list (pack f).
Proof.
  assert (W : forall s, List.length (get f s) = width s) by (destruct s; apply le_length).
  unfold wire_bytes. rewrite (proj1 (encode_exact _ _ W)). unfold chunks, layout, pack, tag.
  cbn [flat_map get]. rewrite !flat_map_app, !le_bits, !vect_to_list_app.
  rewrite app_nil_r, !app_assoc. reflexivity.
Qed.
Section Publish.
Context {frame reference:Type} (valid:reference -> frame -> Prop) (digest_of:reference -> bits 256).
Variable c : @FrameJoin.command frame reference.
Variable frame_eq : forall x y:frame, {x=y}+{x<>y}.
Variable env : @FileProducer.replies frame reference.
Lemma recorded_project covered trace before : recorded before c ->
  recorded (FileProducer.project c covered trace before) c.
Proof.
  unfold recorded, FileProducer.project. induction trace as [|o t IH]; [auto|].
  intros H. specialize (IH H). cbn [fold_right]. destruct o; auto; try (now right).
  destruct ok, covered; auto; now right.
Qed.
(* The returned fields represent the admitted command; intact transport puts
   its bytes on the pins. Neither premise asserts a fence or a receipt. *)
Theorem produced_word_is_published q n target before slot covered f word :
  FrameJoin.run valid before slot -> recorded before c -> represents digest_of f target ->
  (FileProducer.sync_ok env = true -> covered = true) ->
  FileProducer.result (FileProducer.run c frame_eq env q n) = FileProducer.Confirmed target ->
  vect_to_list word = flat_map lanes (wire_bytes f) ->
  let after := FileProducer.project c covered (FileProducer.log (FileProducer.run c frame_eq env q n)) before in
  FrameJoin.run valid after slot /\ published digest_of after word.
Proof.
  intros R A Rep Cover OK T. rewrite wire_exact in T. apply vect_to_list_inj in T.
  pose proof (FileProducer.confirmed_refines c frame_eq env valid q n target before slot covered Cover OK R) as [Run Fence].
  apply FileProducer.confirmation_iff in OK as [E _]. subst target. split; [exact Run|].
  exists f, c. split; [exact T|]. split; [exact Rep|].
  split; [now apply recorded_project|exact Fence].
Qed.
End Publish.
