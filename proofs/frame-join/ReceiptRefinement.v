(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import TypedSemantics Desugaring TypeInference.
Require Import ReceiptMatch.
Require FrameJoin.

(* Independent wire view, in ABI order (low bits first). *)
Record fields := Fields { sid:bits 64; op:bits 64; ticket:bits 64; handle:bits 64; digest:bits 256 }.
Definition tag f := vect_app (sid f) (op f).
Definition pack f := vect_app (vect_app (vect_app (tag f) (ticket f)) (handle f)) (digest f).
Lemma app_injective {T n m} (a a':vect T n) (b b':vect T m) :
  vect_app a b = vect_app a' b' -> a = a' /\ b = b'.
Proof. intro H. apply (f_equal (@vect_split T n m)) in H. rewrite !vect_split_app in H.
  now inversion H. Qed.
Lemma pack_injective f g : pack f = pack g -> f = g.
Proof. destruct f, g. unfold pack, tag; cbn [sid op ticket handle digest]. intro H.
  do 4 (apply app_injective in H; destruct H as [H ?]); congruence. Qed.

Section Body.
Context {reg port:Type} {REnv:Env reg} (R:reg->type) (Sigma:port->ExternalSignature).
Definition pin_sig : tsig string := [("pins",bits_t 1726); ("mode",bits_t 1); ("name",bits_t 128);
  ("write",bits_t 64); ("location",bits_t 64); ("ref",bits_t 688)].
Definition checked_call := tc_action R Sigma tt pin_sig (bits_t 1) (desugar_action tt
  (match_sample (UVar "pins") (UVar "mode") (UVar "name") (UVar "write") (UVar "location") (UVar "ref"))).
Definition typed_call := extract_success checked_call (eq_refl true <: is_success checked_call = true).
Local Notation cons_arg := (@CtxCons (string * type) (fun kt => type_denote (snd kt)) _).
Definition args (bus:bits 1726) (mode:bits 1) (name:bits 128) (write location:bits 64) (ref:bits 688) : tcontext pin_sig :=
  cons_arg ("pins",bits_t 1726) bus (cons_arg ("mode",bits_t 1) mode
  (cons_arg ("name",bits_t 128) name (cons_arg ("write",bits_t 64) write
  (cons_arg ("location",bits_t 64) location (cons_arg ("ref",bits_t 688) ref CtxEmpty))))).
Context (regs:REnv.(env_t) R) (io:forall p, Sig_denote (Sigma p)).
Context (sl al:Log R REnv).
Definition evaluated ctx := interp_action regs io ctx sl al typed_call.
Definition record_at := @Bits.slice 1726 1213 512.
Definition rx_at := @Bits.slice 1726 1212 1.
Definition hash_at := @Bits.slice 688 432 256.
Lemma eval_exact bus mode name write location ref :
  let ctx := args bus mode name write location ref in evaluated ctx =
  Some (al, Ob~(andb (andb (Bits.single (rx_at bus)) (Bits.single mode))
    (@beq_dec _ (@EqDec_type_denote (bits_t 512)) (record_at bus)
      (vect_app (vect_app (vect_app name write) location) (hash_at ref)))), ctx).
Proof. reflexivity. Qed.
Theorem match_true_iff bus mode f ref :
   hash_at ref = digest f -> let ctx := args bus mode (tag f) (ticket f) (handle f) ref in
   evaluated ctx = Some (al, Ob~1, ctx) <->
   Bits.single (rx_at bus) = true /\ Bits.single mode = true /\ record_at bus = pack f.
Proof.
  intro D. cbv zeta. rewrite eval_exact, D. fold (pack f). set (ok := andb _ _).
  assert (forall (ctx:tcontext pin_sig), Some (al, Ob~ok, ctx) = Some (al, Ob~1, ctx) <-> ok = true) as B
    by (destruct ok; intuition discriminate).
  rewrite B. unfold ok. rewrite !Bool.andb_true_iff, beq_dec_iff. tauto.
Qed.
End Body.

(* A 64-byte receipt does not encode the destination, allocation generation or
   bytes. Derive their uniqueness from admission history, not from a supposed
   inverse for BLAKE3 or from the fence bit of the command we want to prove. *)
Section Delivery.
Context {frame reference:Type} (valid:reference -> frame -> Prop).
Local Notation cmd := (@FrameJoin.command frame reference).
Local Notation event := (@FrameJoin.event frame reference).
Definition recorded (h:list event) (c:cmd) := In (FrameJoin.Admit c) h.
Definition unique (h:list event) := forall a b, recorded h a -> recorded h b ->
  FrameJoin.name a = FrameJoin.name b -> a = b.
Lemma admissions_unique h state : FrameJoin.run valid h state -> unique h.
Proof.
  induction 1 as [|h s e s' run IH T]; unfold unique, recorded in *; simpl in *.
  - tauto.
  - destruct T; intros a b [A|A] [B|B] E; try discriminate; try (apply IH; assumption);
      inversion A || inversion B; subst; try congruence.
    + exfalso; eapply H; [exact B|symmetry; exact E].
    + exfalso; eapply H; [exact A|exact E].
Qed.
Variable digest_of : reference -> bits 256.
(* Decode bounded words to abstract identities. No modulo coercion of a
   larger abstract identifier can be used to satisfy this relation. *)
Definition represents (f:fields) (c:cmd) :=
  FrameJoin.name c = FrameJoin.Name (FrameJoin.Session (Bits.to_nat (sid f)))
                                    (FrameJoin.Operation (Bits.to_nat (op f))) /\
  FrameJoin.write_ticket c = FrameJoin.Ticket (Bits.to_nat (ticket f)) /\
  FrameJoin.binding c = FrameJoin.Handle (Bits.to_nat (handle f)) /\
  digest_of (FrameJoin.expected c) = digest f.
(* Trusted publication boundary: the specific producer of THIS incoming word
   has been admitted and fenced. It need not be the consumer's command. *)
Definition published (h:list event) (word:bits 512) :=
  exists f producer, word = pack f /\ represents f producer /\ recorded h producer /\
    FrameJoin.fenced producer h.
Context {reg port:Type} {REnv:Env reg} (R:reg->type) (Sigma:port->ExternalSignature).
Context (regs:REnv.(env_t) R) (io:forall p, Sig_denote (Sigma p)) (sl al:Log R REnv).
Theorem matching_delivery_refines h c v bus mode f ref :
  FrameJoin.run valid h (FrameJoin.Pending c v false) -> recorded h c -> represents f c ->
  published h (record_at bus) -> hash_at ref = digest f ->
  let ctx := args bus mode (tag f) (ticket f) (handle f) ref in
  evaluated R Sigma regs io sl al ctx = Some (al, Ob~1, ctx) ->
  FrameJoin.step valid h (FrameJoin.Pending c v false) (FrameJoin.Receipt c) (FrameJoin.waiting c v true).
Proof.
  intros Run C [Name _] [g [producer [Wire [[Other _] [P F]]]]] D ctx M.
  apply (match_true_iff _ _ _ _ _ _ _ _ _ _ D) in M as [_ [_ Eq]].
  rewrite Wire in Eq. apply pack_injective in Eq. subst g.
  assert (producer = c) by (apply (admissions_unique _ _ Run); [exact P|exact C|congruence]).
  subst producer. now apply FrameJoin.SReceipt.
Qed.
End Delivery.

Section Latch.
Context {reg port:Type} {REnv:Env reg} (R:reg->type) (Sigma:port->ExternalSignature).
Definition latch_sig : tsig string := ("clear",bits_t 1)::("listen",bits_t 1)::("seen",bits_t 1)::pin_sig.
Definition checked_latch := tc_action R Sigma tt latch_sig (bits_t 1) (desugar_action tt
  (receipt_next (UVar "clear") (UVar "listen") (UVar "seen") (UVar "pins") (UVar "mode")
                (UVar "name") (UVar "write") (UVar "location") (UVar "ref"))).
Definition typed_latch := extract_success checked_latch (eq_refl true <: is_success checked_latch = true).
Definition latch_args (clear listen seen:bool) (pins:tcontext pin_sig) : tcontext latch_sig :=
  CtxCons ("clear",bits_t 1) (Ob~clear) (CtxCons ("listen",bits_t 1) (Ob~listen)
  (CtxCons ("seen",bits_t 1) (Ob~seen) pins)).
Context (regs:REnv.(env_t) R) (io:forall p, Sig_denote (Sigma p)) (sl al:Log R REnv).
Definition latch ctx := interp_action regs io ctx sl al typed_latch.
Theorem latch_exact clear listen seen bus mode f ref :
  hash_at ref = digest f ->
  let ctx := latch_args clear listen seen (args bus mode (tag f) (ticket f) (handle f) ref) in
  let matches := Bits.single (rx_at bus) && Bits.single mode &&
    (@beq_dec _ (@EqDec_type_denote (bits_t 512)) (record_at bus) (pack f)) in
  latch ctx = Some (al, Ob~(if clear then false else seen || (listen && matches)), ctx).
Proof. intro D. cbv zeta. unfold pack. rewrite <- D. destruct clear; reflexivity. Qed.
End Latch.

Lemma latch_cases (r listen m:bool) : (r || (listen && m)) = r \/
  (r = false /\ (r || (listen && m)) = true /\ m = true).
Proof. destruct r, listen, m; intuition discriminate. Qed.
(* The ordinary receive substep: old latch = r, no concurrent reset/error,
   retirement, abort or hash completion. The previous projection is waiting,
   hence an already verified+receipted command can only stutter here. *)
Section ReceiveStep.
Context {frame reference:Type} (valid:reference -> frame -> Prop) (digest_of:reference->bits 256).
Context {reg port:Type} {REnv:Env reg} (R:reg->type) (Sigma:port->ExternalSignature).
Context (regs:REnv.(env_t) R) (io:forall p, Sig_denote (Sigma p)) (sl al:Log R REnv).
Theorem receipt_tick_refines h c v r listen bus mode f ref :
  FrameJoin.run valid h (FrameJoin.waiting c v r) -> recorded h c -> represents digest_of f c ->
  (Bits.single (rx_at bus) = true -> published digest_of h (record_at bus)) -> hash_at ref = digest f ->
  let pins := args bus mode (tag f) (ticket f) (handle f) ref in
  let ctx := latch_args false listen r pins in
  exists r', latch R Sigma regs io sl al ctx = Some (al, Ob~r', ctx) /\
    (r' = r \/ (r = false /\ r' = true /\ FrameJoin.step valid h (FrameJoin.waiting c v r)
       (FrameJoin.Receipt c) (FrameJoin.waiting c v r'))).
Proof.
  intros Run C Rep Pub D pins ctx. unfold ctx, pins. rewrite latch_exact by exact D.
  set (m := Bits.single (rx_at bus) && Bits.single mode &&
      @beq_dec _ (@EqDec_type_denote (bits_t 512)) (record_at bus) (pack f)).
  exists (r || (listen && m)). split; [reflexivity|].
  destruct (latch_cases r listen m) as [Stay | [R0 [R1 M]]]; [now left|].
  right. split; [exact R0|]. split; [exact R1|]. rewrite R1. subst r. unfold m in M.
  assert (W : FrameJoin.waiting c v false = FrameJoin.Pending c v false) by (destruct v; reflexivity).
  rewrite W in *. apply Bool.andb_true_iff in M as [M Eq]. apply Bool.andb_true_iff in M as [Rx Join].
  apply beq_dec_iff in Eq. eapply (matching_delivery_refines valid digest_of R Sigma regs io sl al h c v bus mode f ref);
    try eassumption; [now apply Pub|apply match_true_iff; auto].
Qed.
End ReceiveStep.
