(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
From TideGuest Require Import WriterReservation.
Import ListNotations.
Section Combined.
Context {P R Port W:Type} (reserve:P->option R) (arm:P->option Port) (finish:Port->option W).
(* The port is constructed on the held member. Only finish may copy a root,
   publish through the port, or verify its successor. No reopen on refusal. *)
Definition takeover p := match arm p with Some port=>finish port | None=>None end.
Theorem refused_port_drops p r : reserve p=Some r -> arm p=None ->
 start reserve takeover (Some p)=([TryBind;StartTakeover;DropReservation],None).
Proof. intros Hr A;apply failed_takeover_drops_only_reservation with (r:=r);auto. unfold takeover;now rewrite A. Qed.
Theorem serves_only_after_both p r w : snd(start reserve takeover (Some p))=Some(r,w) <->
 reserve p=Some r /\ exists port,arm p=Some port /\ finish port=Some w.
Proof. rewrite served_exact. unfold takeover. split.
 - intros (a & [= <-] & Hr & W0);split;auto. destruct (arm p) eqn:E;try discriminate;eauto.
 - intros [Hr [port [A F]]]. exists p;rewrite A;auto.
Qed.
End Combined.

(* Full stamp equality is an admission check, not a freshness floor. Neither
   an occupied socket nor a port fault may mask a stale request. *)
Section ExactBlock.
Context {S P R W:Type} (same:forall a b:S,{a=b}+{a<>b})
 (reserve:P->option R) (takeover:P->option W).
Definition exact_start want got (admitted:option P) :=
 start reserve takeover (if same got want then admitted else None).
Theorem stale_before_bind want got p : got<>want -> exact_start want got p=([],None).
Proof. intro H;unfold exact_start;destruct (same got want);[contradiction|reflexivity]. Qed.
Theorem bound_selected want got p r w : snd(exact_start want got p)=Some(r,w) <->
 got=want /\ exists a,p=Some a /\ reserve a=Some r /\ takeover a=Some w.
Proof. unfold exact_start;destruct (same got want);[rewrite served_exact|cbn];intuition congruence. Qed.
End ExactBlock.
