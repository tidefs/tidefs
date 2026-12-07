(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort WriteProjection SlotIdentity SlotCycle SlotStable ReceiptTree MessageSchedule MixRound MixSite.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation act := (LoweredSyntax.action unit string (lower_R R) (lower_Sigma Sigma)).
Local Opaque Bits.slice beq_dec vect_app Bits.plus Bits.xor.
Lemma bind_value (s:state) {sig n w} name (a:act sig n) (k:act (n::sig) w) g v r : obs s a g = v -> obs s k (CtxCons _ v g) = r ->
 obs s (LoweredSyntax.Bind name a k) g = r.
Proof. intros <- H. exact H. Qed.
Ltac group_bind v := eapply (bind_value _ _ _ _ _ v); [reflexivity|].
(* The integrated expression may see all slot registers and all outer local
   variables. It uses only the old MixState and the innermost message word. *)
Lemma site_value (s:state) m tail : obs s site_body (CtxCons _ m tail) = mix_round s.[Hash FrameHash.MixState] m.
Proof. set (z := s.[Hash FrameHash.MixState]). unfold site_body.
 eapply (bind_value _ _ _ _ _ (columns z m)).
 - group_bind (group z m 0 4 8 12 0 1). group_bind (group z m 1 5 9 13 2 3).
   group_bind (group z m 2 6 10 14 4 5). group_bind (group z m 3 7 11 15 6 7).
   unfold columns. reflexivity.
 - unfold mix_round. set (k := columns z m). clearbody k.
   group_bind (group k m 0 5 10 15 8 9). group_bind (group k m 1 6 11 12 10 11).
   group_bind (group k m 2 7 8 13 12 13). group_bind (group k m 3 4 9 14 14 15).
   unfold diagonals. reflexivity. Qed.
