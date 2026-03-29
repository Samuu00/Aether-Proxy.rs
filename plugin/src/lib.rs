use std::mem;

// Alloca memoria per un buffer di una determinata grandezza e ne restituisce il puntatore.
#[no_mangle]
pub extern "C" fn alloc(capacity: u32) -> *mut u8 {
    let mut buf: Vec<u8> = Vec::with_capacity(capacity as usize);
    let ptr = buf.as_mut_ptr();
    mem::forget(buf);
    ptr
}

// Dealloca la memoria precedentemente allocata, permettendo al cleanup in-proxy di liberarla.
#[no_mangle]
pub unsafe extern "C" fn dealloc(ptr: *mut u8, capacity: u32) {
    let _ = Vec::from_raw_parts(ptr, 0, capacity as usize);
}

// Punto di ingresso del proxy. Modifica i bytes e ritorna la nuova lunghezza.
#[no_mangle]
pub unsafe extern "C" fn filter(_ptr: *mut u8, len: u32) -> u32 {
    // Modifica dei pacchetti o header andrebbe qui! 
    // Per ora non facciamo alcuna modifica al buffer in-place
    len
}
