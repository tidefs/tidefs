(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
Require Import ExpectedRoot.
(* The block frontend starts only after opening the member writer succeeds.
   `open_volume` owns the independent typed lookup, remaining import checks
   and takeover. A matching expectation alone does not promise a device. *)
Section Export.
Context {Digest Disk Writer Device:Type} (same:Digest->Digest->bool).
Hypothesis equality : forall d e, same d e=true <-> d=e.
Variable open_volume:Disk->Disk*option Writer.
Variable serve:Writer->option Device.
Definition attach floor want selected before :=
 if admit same floor want selected then
   let '(after,owner):=open_volume before in
   (after,match owner with Some w=>serve w | None=>None end)
 else (before,None).
Theorem stale_no_export floor want g d before : want<>d ->
 attach floor (Some want) (Some(g,d)) before=(before,None).
Proof. intro H;unfold attach;destruct (admit _ _ _ _) eqn:E;auto.
 apply (admits_only_selected same equality) in E as (g' & d' & [= _ <-] & _ & [E|E]);congruence. Qed.
Theorem visible_after_admitted_open floor want selected before after dev :
 attach floor want selected before=(after,Some dev) ->
 exists g d w, selected=Some(g,d) /\ floor<=g /\ (want=None \/ want=Some d) /\
 open_volume before=(after,Some w) /\ serve w=Some dev.
Proof. unfold attach;destruct (admit _ _ _ _) eqn:E;[|discriminate].
 destruct (open_volume before) as [disk [w|]] eqn:O;[|discriminate].
 intros [= <- S]. apply (admits_only_selected same equality) in E as (g & d & V & F & W).
 exists g,d,w;auto. Qed.
End Export.
