(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
Require Import ExpectedRoot.
(* host is the result of a non-mutating control-device and feature probe.
   Success does not reserve the platform. The later device start can fail
   after the independently admitted volume writer has published takeover. *)
Section Export.
Context {Digest Disk Writer Device:Type} (same:Digest->Digest->bool).
Hypothesis equality : forall d e, same d e=true <-> d=e.
Variable open_volume:Disk->Disk*option Writer.
Variable serve:Writer->option Device.
Definition attach (host:bool) floor want selected before :=
 if host then
   if admit same floor want selected then
     let '(after,owner):=open_volume before in
     (after,match owner with Some w=>serve w | None=>None end)
   else (before,None)
 else (before,None).
Theorem host_refusal_no_takeover floor want selected before :
 attach false floor want selected before=(before,None).
Proof. reflexivity. Qed.
Theorem stale_no_export host floor want g d before : want<>d ->
 attach host floor (Some want) (Some(g,d)) before=(before,None).
Proof. intro H;destruct host;[|reflexivity]. unfold attach;destruct (admit _ _ _ _) eqn:E;auto.
 apply (admits_only_selected same equality) in E as (g' & d' & [= _ <-] & _ & [E|E]);congruence. Qed.
Theorem visible_after_admitted_open host floor want selected before after dev :
 attach host floor want selected before=(after,Some dev) ->
 host=true /\ exists g d w, selected=Some(g,d) /\ floor<=g /\ (want=None \/ want=Some d) /\
 open_volume before=(after,Some w) /\ serve w=Some dev.
Proof. destruct host;[|discriminate]. unfold attach;destruct (admit _ _ _ _) eqn:E;[|discriminate].
 destruct (open_volume before) as [disk [w|]] eqn:O;[|discriminate].
 intros [= <- S]. apply (admits_only_selected same equality) in E as (g & d & V & F & W).
 split;[reflexivity|exists g,d,w;auto]. Qed.
Theorem failed_start_keeps_takeover floor want selected before after w :
 admit same floor want selected=true -> open_volume before=(after,Some w) -> serve w=None ->
 attach true floor want selected before=(after,None).
Proof. intros A O S;unfold attach;rewrite A,O,S;reflexivity. Qed.
End Export.
