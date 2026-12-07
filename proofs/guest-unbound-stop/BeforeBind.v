(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool NArith.
Import ListNotations.
(* Only the setup path has this state. A live or paused binding must use
   the separate drain protocol; there is no guest memory or I/O step here. *)
Record setup := S { owner:bool; base:option N; queue_handles:nat; region:option N }.
Inductive event := ReleaseQueue | ReplyBase (cursor:N).
Definition stop s valid := match owner s, valid, base s with
 | true,true,Some n=>(S true None 0 (region s), [ReleaseQueue;ReplyBase n])
 | _,_,_=>(s,[]) end.
Theorem reply_exact s valid n : In (ReplyBase n) (snd(stop s valid)) <-> owner s=true /\ valid=true /\ base s=Some n.
Proof. destruct s as [o [b|] h r], o, valid; simpl; intuition congruence. Qed.
Theorem release_before_reply s valid n : In (ReplyBase n) (snd(stop s valid)) ->
 stop s valid=(S true None 0 (region s),[ReleaseQueue;ReplyBase n]).
Proof. rewrite reply_exact;destruct s as [o b h r];simpl;intros [-> [-> ->]];reflexivity. Qed.
Theorem no_stale_reply s v n : In (ReplyBase n) (snd(stop s v)) -> snd(stop(fst(stop s v)) true)=[].
Proof. intro H;apply release_before_reply in H;rewrite H;reflexivity. Qed.
Theorem refusal_unchanged s valid : snd(stop s valid)=[] -> fst(stop s valid)=s.
Proof. destruct s as [o [b|] h r],o,valid; simpl;congruence. Qed.
