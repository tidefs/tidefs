(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Arith.PeanoNat Bool.Bool.
Require TakeoverReceipt VolumePublication VolumeMapWrite VolumeRange Row Frame Frontier RootCatalog RootHeader SelectedFile GenesisScan VolumeCut.
Import ListNotations.
Section FinalMedium.
(* All reads below are on the quiescent image AFTER both label writes, not
   the preview made before publication. No unrelated data scan is required. *)
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (size:N) (ctx:RootHeader.context)
 (eqe:forall x y:VolumeMapWrite.entry,{x=y}+{x<>y}).
Definition finish links even p b x y old roots stamp cursor id cap cache updates :=
 let new:=TakeoverReceipt.successor old roots stamp in
 match TakeoverReceipt.gather links (VolumeCut.version new) even p b x y with
 | GenesisScan.Retained _=> TakeoverReceipt.joined andb (TakeoverReceipt.pair_ok p b old) (TakeoverReceipt.pair_ok x y new) &&
 (match Frontier.read_root hash disk ctx size roots with Some n=>N.eqb n cursor|None=>false end) &&
 VolumePublication.preview eqe hash disk size cursor ctx roots id cap cache updates
 | _=>false end.
Theorem final_root links even p b x y old roots stamp cursor id cap cache updates : let new:=TakeoverReceipt.successor old roots stamp in
 VolumeCut.version old<VolumeCut.version new -> finish links even p b x y old roots stamp cursor id cap cache updates=true <->
 TakeoverReceipt.gather links (VolumeCut.version new) even p b x y=GenesisScan.Retained [old;new] /\
 TakeoverReceipt.mirror p b=Some old /\ TakeoverReceipt.mirror x y=Some new /\
 Frontier.read_root hash disk ctx size roots=Some cursor /\ VolumePublication.preview eqe hash disk size cursor ctx roots id cap cache updates=true.
Proof. intros new G;unfold finish;fold new;destruct (TakeoverReceipt.gather _ _ _ _ _ _ _) as [err|rs] eqn:S;[intuition discriminate|].
 unfold TakeoverReceipt.joined;rewrite !Bool.andb_true_iff;split.
 - intros [[[P Q] F] V];pose proof (TakeoverReceipt.gathered _ _ _ _ _ _ _ _ _ _ G P Q S) as ->;apply TakeoverReceipt.pair_ok_exact in P,Q;destruct (Frontier.read_root _ _ _ _ _) eqn:E;try discriminate;apply N.eqb_eq in F;subst;auto.
 - intros ([= ->]&P&Q&F&V);rewrite F,N.eqb_refl;apply TakeoverReceipt.pair_ok_exact in P,Q;auto. Qed.
Definition bytes_at roots id i := match RootCatalog.load hash disk size ctx roots with None=>None|Some es=>
 match VolumePublication.mapped hash disk size ctx es (RootReferences.revision (RootCatalog.get roots RootCatalog.Cat)) id with None=>None|Some actual=>VolumePublication.map_at hash disk size ctx id actual i end end.
Theorem written_range links even p b x y old roots stamp cursor id cap cache updates page pos input q before : let new:=TakeoverReceipt.successor old roots stamp in
 VolumeCut.version old<VolumeCut.version new -> Forall (fun e=>Row.fits (VolumeMapWrite.row e)) cache ->
 finish links even p b x y old roots stamp cursor id cap cache updates=true -> 0<page -> pos+length input<=N.to_nat cap -> pos<=q<pos+length input -> VolumeRange.plan before page (N.to_nat cap) pos input=Some updates ->
 option_map (fun bytes=>nth (q mod page) bytes 0%N) (bytes_at roots id (q/page))=Some(nth (q-pos) input 0%N).
Proof. intros new G Fit OK Pg B Q Plan;apply (final_root _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in OK as (_&_&_&_&V).
 destruct (VolumePublication.preview_catalog _ _ _ _ _ _ _ _ _ _ _ Fit V) as (es&C&M&A).
 set (reader:=fun (_:option unit) (_:RootCatalog.record) (_:list Catalog.envelope)=>Some tt).
 assert (R:SelectedFile.recover hash disk ctx size reader ([]++[new])=Some (SelectedFile.V tt new es)).
 { cbn [SelectedFile.recover RootCatalog.walk app];unfold SelectedFile.load,RootCatalog.checked_visit;change (RootCatalog.roots new) with roots;rewrite C;reflexivity. }
 pose proof (VolumePublication.selected_range hash disk size ctx reader eqe [] new _ cursor id cap cache updates page pos input q before Fit V R Pg B Q Plan) as Z.
 unfold VolumePublication.observed in Z;cbn [SelectedFile.entries SelectedFile.source] in Z;change (SelectedFile.revision new) with (RootReferences.revision (RootCatalog.get roots RootCatalog.Cat)) in Z;unfold bytes_at;rewrite C;exact Z. Qed.
End FinalMedium.
(* A label success is only provisional. A failed final read cannot result in
   an acknowledged write or authorize a later flush on this owner. *)
Inductive outcome := Fenced | Accepted.
Definition settle published rechecked := if published:bool then if rechecked:bool then Accepted else Fenced else Fenced.
Lemma flush_authority p r : settle p r=Accepted <-> p=true /\ r=true.
Proof. destruct p,r;cbn;intuition discriminate. Qed.
