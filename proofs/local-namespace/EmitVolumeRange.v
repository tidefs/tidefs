(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require VolumeRange EditLayout EditBytes EmitEditBytes EmitEditLayout.
Local Open Scope string_scope.
Definition pred (x:string) := "(" ++ x ++ " - 1)".
Definition ends := let '(a,b):=VolumeRange.ends_with pred EmitEditLayout.divide "CHUNK" "offset" "end" in "(" ++ a ++ ", " ++ b ++ ")".
Definition width := EditLayout.width_with EmitEditLayout.sub EmitEditLayout.meet "v.capacity" "base" "CHUNK".
Definition piece := let '(lo,hi):=VolumeRange.endpoints_with EmitEditBytes.high EmitEditBytes.low EmitEditBytes.add "base" "width" "offset" "end" in
 let '(dst,src,n):=EditBytes.offsets_with EmitEditBytes.sub "base" "offset" "lo" "hi" in "{
        let base = ord * CHUNK;
        let width = " ++ width ++ ";
        let mut bytes = match v.chunks.get(&ord) {
            Some(p) => reader.read_frame(p)?,
            None => vec![0; width as usize],
        };
        if bytes.len() as u64 != width { return Err(Error::InvalidVolume); }
        let lo = " ++ lo ++ ";
        let hi = " ++ hi ++ ";
        let dst = (" ++ dst ++ ") as usize;
        let src = (" ++ src ++ ") as usize;
        let n = (" ++ n ++ ") as usize;
        bytes[dst..dst+n].copy_from_slice(&data[src..src+n]);
        Ok(bytes)
}".
Definition plan := "{
    let mut updates = Vec::new();
    for ord in first..=last {
        let bytes = volume_piece(self.member.reader(), v, offset, end, data, ord).inspect_err(|_| self.member.fenced = true)?;
        updates.push((ord, bytes));
    }
    updates
}".
Set Printing Width 2000.
Redirect "volume-range-ends" Eval vm_compute in ends.
Redirect "volume-range-piece" Eval vm_compute in piece.
Redirect "volume-range-plan" Eval vm_compute in plan.
